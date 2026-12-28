//! The Radarr and Sonarr scanners (`server/lib/scanners/radarr`, `sonarr`).
//!
//! Every title of every sync-enabled server
//! updates its media (processing, available, service ids), then titles left
//! processing that no server knows any more are reset to unknown and their
//! approved requests declined — only when every server of that quality was
//! scanned and none came back empty.
//!
//! Labelled servers take no part in that: each is scanned after it, into
//! its own status rows ([`labelled`]).

mod labelled;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::sync::Mutex;

use anyhow::{anyhow, Context, Result};
use serde_json::Value;

use super::scanbase::{array_of, js_truthy, str_of, uniq_with, Kind, Scan, PROCESSING, UNKNOWN};
use super::scanmedia::{MovieOpts, ProcessableSeason, ShowOpts};
use super::scantmdb::{provider_show, seasons_of, tv_for_scan, tvdb_show_id};
use super::JobCtx;
use crate::db::{Bind, Db, MediaRow};
use crate::media::js_string;
use crate::servarr::api_timeout;
use crate::serviceslot::{default_servers, opted_in, Slot};
use crate::settings::Settings;
use crate::sync::lock;
use crate::typeorm::strict_eq;

/// `radarrScanner`.
pub static RADARR: Kind = Kind::server("radarr-scan", "Radarr Scan");
/// `sonarrScanner`.
pub static SONARR: Kind = Kind::server("sonarr-scan", "Sonarr Scan");

/// `MediaRequestStatus.APPROVED`.
const APPROVED: i64 = 2;
/// The *arr scanners' bundle size.
const BUNDLE: usize = 50;

/// `radarrScanner.run()` (job `radarr-scan`).
///
/// # Errors
///
/// None: like Node's, a failed scan is logged.
pub async fn run_radarr(job: &JobCtx) -> Result<()> {
    Box::pin(run(job, Arr::Radarr)).await;
    Ok(())
}

/// `sonarrScanner.run()` (job `sonarr-scan`).
///
/// # Errors
///
/// None: like Node's, a failed scan is logged.
pub async fn run_sonarr(job: &JobCtx) -> Result<()> {
    Box::pin(run(job, Arr::Sonarr)).await;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arr {
    Radarr,
    Sonarr,
}

impl Arr {
    const fn kind(self) -> &'static Kind {
        match self {
            Self::Radarr => &RADARR,
            Self::Sonarr => &SONARR,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Radarr => "Radarr",
            Self::Sonarr => "Sonarr",
        }
    }

    /// The settings section of its servers.
    const fn section(self) -> &'static str {
        match self {
            Self::Radarr => "/radarr",
            Self::Sonarr => "/sonarr",
        }
    }

    /// The `mediaType` of its titles.
    const fn media_type(self) -> &'static str {
        match self {
            Self::Radarr => "movie",
            Self::Sonarr => "tv",
        }
    }

    /// Where it lists its titles, and what a failure to is called.
    const fn list(self) -> (&'static str, &'static str) {
        match self {
            Self::Radarr => ("/movie", "[Radarr] Failed to retrieve movies"),
            Self::Sonarr => ("/series", "[Sonarr] Failed to retrieve series"),
        }
    }

    /// How a title is asked for: the path, the id parameter (also the
    /// answer's field), and what it is called.
    const fn lookup(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Radarr => ("/movie", "tmdbId", "movie"),
            Self::Sonarr => ("/series", "tvdbId", "series"),
        }
    }
}

/// The labelled servers of one section.
fn labelled_servers(settings: &Settings, arr: Arr) -> Vec<Value> {
    settings
        .get(arr.section())
        .and_then(Value::as_array)
        .map(|servers| servers.iter().filter(|s| opted_in(s)).cloned().collect())
        .unwrap_or_default()
}

async fn run(job: &JobCtx, arr: Arr) {
    let scan = Scan::start(job, arr.kind());
    let mut run = ArrRun {
        scan: &scan,
        arr,
        servers: Vec::new(),
        scanned: Mutex::new(HashSet::new()),
        scanned_4k: Mutex::new(HashSet::new()),
        pursued: Mutex::default(),
    };
    if let Err(e) = Box::pin(run.servers_scan()).await {
        scan.error("Scan interrupted", &e);
    }
    // Whatever became of it: neither kind of server waits for the other.
    Box::pin(labelled::scan(&run)).await;
    scan.end();
}

/// Which qualities the orphan cleanup may run for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Cleanup {
    standard: bool,
    uhd: bool,
}

/// `didScanStandard` / `didScan4k` after the servers loop: a quality is
/// cleaned up when it has servers, all of them were scanned (none has sync
/// disabled or failed to answer), and none returned an empty list.
/// `results` holds, per server, whether it was scanned and whether it
/// returned nothing.
fn cleanup_flags(servers: &[Value], enable4k: bool, results: &[(bool, bool)]) -> Cleanup {
    let is_4k = |s: &Value| enable4k && js_truthy(s.get("is4k"));
    let mut flags = Cleanup::default();
    let mut empty = Cleanup::default();
    for (server, (scanned, was_empty)) in servers.iter().zip(results) {
        if !scanned {
            continue;
        }
        if is_4k(server) {
            flags.uhd = true;
            empty.uhd |= was_empty;
        } else {
            flags.standard = true;
            empty.standard |= was_empty;
        }
    }
    let all_scanned = |four_k: bool| {
        servers
            .iter()
            .zip(results)
            .filter(|(s, _)| is_4k(s) == four_k)
            .all(|(_, (scanned, _))| *scanned)
    };
    Cleanup {
        standard: flags.standard && all_scanned(false) && !empty.standard,
        uhd: flags.uhd && all_scanned(true) && !empty.uhd,
    }
}

/// `uniqWith(settings.radarr, same hostname, port and baseUrl)`.
fn unique_servers(servers: &[Value]) -> Vec<Value> {
    let same = |a: &Value, b: &Value, key: &str| match (a.get(key), b.get(key)) {
        (None, None) => true,
        (Some(x), Some(y)) => strict_eq(x, y),
        _ => false,
    };
    uniq_with(servers, |a, b| {
        same(a, b, "hostname") && same(a, b, "port") && same(a, b, "baseUrl")
    })
}

struct ArrRun<'s> {
    scan: &'s Scan<'s>,
    arr: Arr,
    /// The servers holding the copies `media` describes: labelled ones are
    /// never among them.
    servers: Vec<Value>,
    scanned: Mutex<HashSet<i64>>,
    scanned_4k: Mutex<HashSet<i64>>,
    pursued: Mutex<Pursued>,
}

/// What the servers still pursue, for the resets left to the end of a run.
#[derive(Debug, Default)]
struct Pursued {
    /// (TMDB id, 4K) → the seasons monitored with nothing downloaded (none
    /// for a movie); unmonitored titles aren't listed.
    processing: HashMap<(i64, bool), HashSet<i64>>,
    /// Series whose processing failed: (TVDB id, 4K).
    failed: HashSet<(i64, bool)>,
    /// The TMDB id each processed series resolved to, by TVDB id: a failure
    /// can come before its TMDB id is known.
    tmdb_by_tvdb: HashMap<i64, i64>,
    /// Titles a server couldn't be asked about again: (TMDB id, 4K).
    unconfirmed: HashSet<(i64, bool)>,
}

impl Pursued {
    /// Whether a title (or one of its seasons) the scan found abandoned is
    /// abandoned for good: every server of the quality was scanned
    /// (`complete`), none failed on it, and none pursues it.
    fn abandoned(&self, complete: bool, tmdb_id: i64, four_k: bool, season: Option<i64>) -> bool {
        let failed = self
            .failed
            .iter()
            .any(|(tvdb, f)| *f == four_k && self.tmdb_by_tvdb.get(tvdb) == Some(&tmdb_id));
        let pursued = self.processing.get(&(tmdb_id, four_k));
        let still = season.map_or_else(
            || pursued.is_some(),
            |n| pursued.is_some_and(|seasons| seasons.contains(&n)),
        );
        complete && !failed && !still && !self.unconfirmed.contains(&(tmdb_id, four_k))
    }
}

impl ArrRun<'_> {
    const fn enable4k(&self) -> bool {
        match self.arr {
            Arr::Radarr => self.scan.enable4k_movie,
            Arr::Sonarr => self.scan.enable4k_show,
        }
    }

    fn server_4k(&self, server: &Value) -> bool {
        self.enable4k() && js_truthy(server.get("is4k"))
    }

    async fn call(
        &self,
        server: &Value,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Vec<Value>> {
        let job = self.scan.job;
        let call = job.state.servarr.call(
            server,
            reqwest::Method::GET,
            path,
            query,
            None,
            api_timeout(&job.settings),
        );
        let answer = job
            .unless_cancelled(call)
            .await
            .ok_or_else(|| anyhow!("Sync was aborted."))??;
        match answer {
            Value::Array(items) => Ok(items),
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Object(_) => Err(anyhow!("an answer that isn't a list")),
        }
    }

    async fn servers_scan(&mut self) -> Result<()> {
        let scan = self.scan;
        let settings = &scan.job.settings;
        self.servers = unique_servers(&default_servers(settings, self.arr.section()));
        let mut listed = self.servers.clone();
        listed.extend(labelled_servers(settings, self.arr));
        scan.set_list(&listed);
        let name = self.arr.name();
        let mut results = Vec::new();
        for server in self.servers.clone() {
            scan.set_current(&server);
            let server_name = js_string(server.get("name"));
            if !js_truthy(server.get("syncEnabled")) {
                scan.debug(&format!(
                    "Sync not enabled. Skipping {name} server: {server_name}"
                ));
                results.push((false, false));
                continue;
            }
            scan.info(&format!(
                "Beginning to process {name} server: {server_name}"
            ));
            let (path, what) = self.arr.list();
            let items = match self.call(&server, path, &[]).await.context(what) {
                Ok(items) => items,
                Err(e) => {
                    scan.error(&format!("Skipping {name} server: {server_name}"), &e);
                    results.push((false, false));
                    continue;
                }
            };
            scan.set_total(i64::try_from(items.len()).unwrap_or(i64::MAX));
            results.push((true, items.is_empty()));
            if items.is_empty() {
                let noun = match self.arr {
                    Arr::Radarr => "movies",
                    Arr::Sonarr => "series",
                };
                scan.warn(&format!("{name} server {server_name} returned no {noun}. Orphan cleanup for this profile type will be skipped."));
            }
            let (this, server) = (&*self, &server);
            scan.bundles(&items, BUNDLE, |item| async move {
                this.process_item(server, &item).await;
            })
            .await?;
        }
        let flags = cleanup_flags(&self.servers, self.enable4k(), &results);
        self.recheck_resets(flags).await?;
        scan.check()?;
        {
            let pursued = std::mem::take(&mut *lock(&self.pursued));
            scan.resolve_resets(&|tmdb_id, four_k, season| {
                let complete = if four_k { flags.uhd } else { flags.standard };
                pursued.abandoned(complete, tmdb_id, four_k, season)
            })
            .await?;
        }
        self.cleanup(flags).await?;
        scan.info(&format!("{name} scan complete"));
        Ok(())
    }

    async fn process_item(&self, server: &Value, item: &Value) {
        match self.arr {
            Arr::Radarr => self.process_movie(server, item).await,
            Arr::Sonarr => self.process_series(server, item).await,
        }
    }

    /// Scan the titles about to be reset once more, as their servers list
    /// them now: a server's list is minutes old by the end of a run, and a
    /// request approved since then had its title monitored again.
    async fn recheck_resets(&self, flags: Cleanup) -> Result<()> {
        // `None` is the title itself, as in `Pursued::abandoned`.
        let mut candidates: BTreeMap<(i64, bool), BTreeSet<Option<i64>>> = BTreeMap::new();
        {
            let resets = lock(&self.scan.resets);
            for key in &resets.media {
                candidates.entry(*key).or_default().insert(None);
            }
            for (key, (numbers, _)) in &resets.seasons {
                let seasons = candidates.entry(*key).or_default();
                seasons.extend(numbers.iter().copied().map(Some));
            }
        }
        // The qualities with a server that stopped answering: waiting for its
        // timeout once per title could take hours.
        let mut silent = HashSet::new();
        for ((media_id, four_k), seasons) in candidates {
            self.scan.check()?;
            let db = &self.scan.job.state.db;
            let Some(media) = db.media_by_ids(&[media_id], false).await?.pop() else {
                continue;
            };
            let complete = if four_k { flags.uhd } else { flags.standard };
            let ids: Vec<i64> = {
                let pursued = lock(&self.pursued);
                if !seasons
                    .iter()
                    .any(|s| pursued.abandoned(complete, media.tmdb_id, four_k, *s))
                {
                    continue;
                }
                match self.arr {
                    Arr::Radarr => vec![media.tmdb_id],
                    Arr::Sonarr => pursued
                        .tmdb_by_tvdb
                        .iter()
                        .filter(|(_, tmdb)| **tmdb == media.tmdb_id)
                        .map(|(tvdb, _)| *tvdb)
                        .collect(),
                }
            };
            if silent.contains(&four_k) {
                lock(&self.pursued)
                    .unconfirmed
                    .insert((media.tmdb_id, four_k));
                continue;
            }
            for id in ids {
                if !self.rescan(id, media.tmdb_id, four_k).await {
                    silent.insert(four_k);
                    break;
                }
            }
        }
        Ok(())
    }

    /// Process the title `id` again from every server of its quality;
    /// `false` once one of them doesn't answer at all.
    async fn rescan(&self, id: i64, tmdb_id: i64, four_k: bool) -> bool {
        let (path, key, noun) = self.arr.lookup();
        for server in &self.servers {
            if self.server_4k(server) != four_k {
                continue;
            }
            match self.call(server, path, &[(key, id.to_string())]).await {
                Ok(items) => {
                    for item in &items {
                        if item.get(key).and_then(Value::as_i64) == Some(id) {
                            self.process_item(server, item).await;
                        }
                    }
                }
                Err(e) => {
                    lock(&self.pursued).unconfirmed.insert((tmdb_id, four_k));
                    tracing::warn!(
                        label = self.scan.kind.label,
                        errorMessage = %format!("{e:#}"),
                        "Could not confirm {noun} {id} against {} server {}. Not resetting it.",
                        self.arr.name(),
                        js_string(server.get("name"))
                    );
                    // An error status is an answer: the next title may be fine.
                    if crate::outbound::no_answer(&e) {
                        self.scan.warn(&format!(
                            "{} server {} stopped answering. Not resetting the titles left to check.",
                            self.arr.name(),
                            js_string(server.get("name"))
                        ));
                        return false;
                    }
                }
            }
        }
        true
    }

    fn mark_scanned(&self, server: &Value, id: i64) {
        let set = if self.server_4k(server) {
            &self.scanned_4k
        } else {
            &self.scanned
        };
        lock(set).insert(id);
    }

    fn service_opts(server: &Value, item: &Value) -> (Option<i64>, Option<i64>, Option<String>) {
        (
            server.get("id").and_then(Value::as_i64),
            item.get("id").and_then(Value::as_i64),
            str_of(item, "titleSlug").map(str::to_owned),
        )
    }

    /// `processRadarrMovie(movie)`.
    async fn process_movie(&self, server: &Value, movie: &Value) {
        let tmdb_id = movie.get("tmdbId").and_then(Value::as_i64);
        if let Some(id) = tmdb_id {
            self.mark_scanned(server, id);
        }
        let title = js_string(movie.get("title")).into_owned();
        let result = async {
            let tmdb_id = tmdb_id.ok_or_else(|| anyhow!("a movie without a TMDB id"))?;
            let o = Self::movie_opts(server, movie, self.server_4k(server));
            if o.processing {
                lock(&self.pursued)
                    .processing
                    .entry((tmdb_id, o.is4k))
                    .or_default();
            }
            self.scan.process_movie(tmdb_id, &o).await
        };
        if let Err(e) = result.await {
            tracing::error!(
                label = self.scan.kind.label,
                errorMessage = %format!("{e:#}"),
                title = %title,
                "Failed to process Radarr media"
            );
        }
    }

    /// What a Radarr `movie` of `server` says about its copy.
    fn movie_opts(server: &Value, movie: &Value, four_k: bool) -> MovieOpts {
        let has_file = movie.get("hasFile").is_none_or(|v| js_truthy(Some(v)));
        let (service_id, external_service_id, external_service_slug) =
            Self::service_opts(server, movie);
        MovieOpts {
            is4k: four_k,
            service_id,
            external_service_id,
            external_service_slug,
            processing: !has_file && js_truthy(movie.get("monitored")),
            has_file,
            ..MovieOpts::new(&js_string(movie.get("title")))
        }
    }

    /// `processSonarrSeries(series)`.
    async fn process_series(&self, server: &Value, series: &Value) {
        let tvdb_id = series.get("tvdbId").and_then(Value::as_i64);
        if let Some(id) = tvdb_id {
            self.mark_scanned(server, id);
        }
        if let Err(e) = Box::pin(self.try_series(server, series, tvdb_id)).await {
            if let Some(tvdb) = tvdb_id {
                let four_k = self.server_4k(server);
                lock(&self.pursued).failed.insert((tvdb, four_k));
            }
            tracing::error!(
                label = self.scan.kind.label,
                errorMessage = %format!("{e:#}"),
                title = %js_string(series.get("title")),
                "Failed to process Sonarr media"
            );
        }
    }

    async fn try_series(
        &self,
        server: &Value,
        series: &Value,
        tvdb_known: Option<i64>,
    ) -> Result<()> {
        let tvdb = tvdb_known.ok_or_else(|| anyhow!("a series without a TVDB id"))?;
        crate::episodeorder::track_order(server, series);
        let (tmdb_id, show) = self.show_of(series, tvdb).await?;
        lock(&self.pursued).tmdb_by_tvdb.insert(tvdb, tmdb_id);
        let four_k = self.server_4k(server);
        let unaired = labelled::unaired_seasons(&show, crate::clock::now_millis());
        let (mut seasons, listed) = self
            .series_seasons(server, series, tvdb, (tmdb_id, show), Slot::quality(four_k))
            .await?;
        // TMDB can list a season before TVDB. On a monitored series, keep
        // waiting only for unlisted seasons with an approved request. This
        // also covers the first scan, before any season rows exist. Once
        // Sonarr has a season list, old missing seasons can still reset.
        let missing = |season: &ProcessableSeason| {
            (listed.is_empty() || unaired.contains(&season.season_number))
                && !listed
                    .iter()
                    .any(|s| s.season_number == season.season_number)
        };
        if js_truthy(series.get("monitored")) && seasons.iter().any(missing) {
            let waiting =
                requested_seasons(&self.scan.job.state.db, tmdb_id, Slot::quality(four_k)).await?;
            for season in &mut seasons {
                if waiting.contains(&season.season_number) && missing(season) {
                    season.processing = true;
                }
            }
        }
        {
            let mut pursued = lock(&self.pursued);
            for season in seasons.iter().filter(|s| s.processing) {
                pursued
                    .processing
                    .entry((tmdb_id, four_k))
                    .or_default()
                    .insert(season.season_number);
            }
        }
        self.scan
            .process_show(
                tmdb_id,
                Some(tvdb),
                &seasons,
                &Self::show_opts(server, series, four_k),
            )
            .await
    }

    /// What a Sonarr `series` of `server` says about its copy, its seasons
    /// aside.
    fn show_opts(server: &Value, series: &Value, four_k: bool) -> ShowOpts {
        let (service_id, external_service_id, external_service_slug) =
            Self::service_opts(server, series);
        ShowOpts {
            service_id,
            external_service_id,
            external_service_slug,
            title: js_string(series.get("title")).into_owned(),
            is4k: four_k,
            ..ShowOpts::default()
        }
    }

    /// The TMDB show a Sonarr series is, with its id.
    async fn show_of(&self, series: &Value, tvdb: i64) -> Result<(i64, Value)> {
        let job = self.scan.job;
        let known = job
            .state
            .db
            .rows(
                r#"SELECT CAST("tmdbId" AS BIGINT) AS "tmdbId" FROM "media" WHERE "tvdbId" = ?1 LIMIT 1"#,
                &[Bind::Int(tvdb)],
            )
            .await?;
        let known = known
            .first()
            .and_then(|r| r.get("tmdbId"))
            .and_then(Value::as_i64)
            .filter(|id| *id != 0);
        let show = match known {
            Some(id) => tv_for_scan(job, id).await?,
            None => {
                new_show(
                    || tvdb_show_id(job, tvdb),
                    tvdb,
                    sonarr_tmdb_id(series),
                    |id| tv_for_scan(job, id),
                )
                .await?
            }
        };
        let tmdb_id = show
            .get("id")
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow!("TMDB answered without an id"))?;
        Ok((tmdb_id, show))
    }

    /// The seasons of `show` as `server` has those of the same number in
    /// `series`, and every season the server lists.
    async fn series_seasons(
        &self,
        server: &Value,
        series: &Value,
        tvdb: i64,
        (tmdb_id, show): (i64, Value),
        slot: Slot,
    ) -> Result<(Vec<ProcessableSeason>, Vec<ProcessableSeason>)> {
        let job = self.scan.job;
        let four_k = slot == Slot::Uhd;
        let show = provider_show(job, show).await?;
        let settings = job.current_settings().await?;
        let specials = js_truthy(settings.get("/main/enableSpecialEpisodes"));
        let aired;
        let sonarr = if crate::episodeorder::other_order(series).is_some() {
            aired = self.aired_seasons(server, series, tvdb).await?;
            aired.as_slice()
        } else {
            array_of(series, "seasons")
        };
        // Only Sonarr 5 says how many episodes of a season are monitored.
        let requested = if sonarr.iter().any(lacks_monitored_count) {
            requested_episode_seasons(&job.state.db, tmdb_id, slot).await?
        } else {
            BTreeSet::new()
        };
        let seasons = sonarr_seasons(&seasons_of(&show, specials), sonarr, four_k, &requested);
        let listed: Vec<(i64, i64)> = sonarr
            .iter()
            .filter_map(|s| Some((s.get("seasonNumber")?.as_i64()?, 0)))
            .collect();
        Ok((seasons, sonarr_seasons(&listed, sonarr, four_k, &requested)))
    }

    /// The seasons of a series Sonarr numbers in another order than the
    /// aired one, counted per aired season: Sonarr's own season N holds
    /// other episodes than the aired season N the provider lists.
    async fn aired_seasons(&self, server: &Value, series: &Value, tvdb: i64) -> Result<Vec<Value>> {
        let id = js_string(series.get("id")).into_owned();
        let episodes = self
            .call(server, "/episode", &[("seriesId", id)])
            .await
            .context("[Sonarr] Failed to retrieve episodes")?;
        let catalog = crate::episodeorder::aired_catalog(&self.scan.job.state.outbound, tvdb)
            .await
            .context("[TVDB] Failed to load the aired episode order")?;
        Ok(crate::episodeorder::aired_seasons(&catalog, &episodes))
    }

    /// The title `server` has under this id (TMDB for a movie, TVDB for a
    /// series) right now, asked for on its own.
    async fn find_in(&self, server: &Value, id: i64) -> Result<Option<Value>> {
        let (path, key, _) = self.arr.lookup();
        let items = self.call(server, path, &[(key, id.to_string())]).await?;
        Ok(items
            .into_iter()
            .find(|i| i.get(key).and_then(Value::as_i64) == Some(id)))
    }

    /// `existsInAnyServer(id, is4k)`, asked of `servers`. One that can't be
    /// asked counts as having the title.
    async fn exists_in(&self, servers: impl Iterator<Item = &Value> + Send, id: i64) -> bool {
        let (_, _, noun) = self.arr.lookup();
        for server in servers {
            match self.find_in(server, id).await {
                Ok(Some(_)) => return true,
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(
                        label = self.scan.kind.label,
                        errorMessage = %format!("{e:#}"),
                        "Could not confirm {noun} {id} against {} server {}. Skipping cleanup for it.",
                        self.arr.name(),
                        js_string(server.get("name"))
                    );
                    return true;
                }
            }
        }
        false
    }

    /// The titles of this scanner's type still processing in one quality.
    async fn processing_media(&self, four_k: bool) -> Result<Vec<MediaRow>> {
        let db = &self.scan.job.state.db;
        let media_type = self.arr.media_type();
        let column = if four_k { "status4k" } else { "status" };
        let rows = db
            .rows(
                &format!(
                    r#"SELECT CAST("id" AS BIGINT) AS "id" FROM "media" WHERE "mediaType" = ?1 AND "{column}" = ?2 ORDER BY "id" ASC"#
                ),
                &[Bind::Text(media_type.to_owned()), Bind::Int(PROCESSING)],
            )
            .await?;
        let ids: Vec<i64> = rows
            .iter()
            .filter_map(|r| r.get("id").and_then(Value::as_i64))
            .collect();
        db.media_by_ids(&ids, true).await
    }

    /// `cleanupOrphanedMovies` / `cleanupOrphanedShows`.
    async fn cleanup(&self, flags: Cleanup) -> Result<()> {
        let (noun, title_kind) = match self.arr {
            Arr::Radarr => ("movie", "Movie"),
            Arr::Sonarr => ("show", "Show"),
        };
        for four_k in [false, true] {
            let enabled = if four_k { flags.uhd } else { flags.standard };
            if !enabled {
                if !four_k {
                    self.scan.info(&format!(
                        "Skipping orphaned {noun} cleanup: no standard {} servers were scanned.",
                        self.arr.name()
                    ));
                } else if self.enable4k() {
                    self.scan.info(&format!(
                        "Skipping orphaned 4K {noun} cleanup: no 4K {} servers were scanned.",
                        self.arr.name()
                    ));
                }
                continue;
            }
            for media in self.processing_media(four_k).await? {
                self.scan.check()?;
                self.cleanup_one(media, four_k, title_kind).await?;
            }
        }
        Ok(())
    }

    async fn cleanup_one(&self, media: MediaRow, four_k: bool, title_kind: &str) -> Result<()> {
        let set = if four_k {
            &self.scanned_4k
        } else {
            &self.scanned
        };
        let id = match self.arr {
            Arr::Radarr => Some(media.tmdb_id),
            Arr::Sonarr => media.tvdb_id.filter(|t| *t != 0),
        };
        let Some(id) = id else {
            return Ok(());
        };
        if lock(set).contains(&id) {
            return Ok(());
        }
        let of_quality = self
            .servers
            .iter()
            .filter(|s| js_truthy(s.get("syncEnabled")) && self.server_4k(s) == four_k);
        if self.exists_in(of_quality, id).await {
            return Ok(());
        }
        let requests = self.scan.approved_requests(media.id, four_k).await?;
        let after = orphaned(&media, four_k);
        super::scanmedia::save_existing(self.scan, media.clone(), after.clone(), Vec::new())
            .await?;
        self.scan.decline_orphaned(&after, &requests).await?;
        let server = if four_k {
            format!("4K {}", self.arr.name())
        } else {
            self.arr.name().to_owned()
        };
        let reset = if four_k { "4K status" } else { "Status" };
        let label = match self.arr {
            Arr::Radarr => format!("{title_kind} {}", media.tmdb_id),
            Arr::Sonarr => format!("{title_kind} {} (tvdb: {id})", media.tmdb_id),
        };
        self.scan.info(&format!(
            "{label} not found in any {server} server. {reset} reset to UNKNOWN."
        ));
        Ok(())
    }
}

/// An orphaned title reset: the quality's status, and its processing
/// seasons, back to unknown.
fn orphaned(media: &MediaRow, four_k: bool) -> MediaRow {
    let mut after = media.clone();
    if four_k {
        after.status4k = UNKNOWN;
    } else {
        after.status = UNKNOWN;
    }
    for season in &mut after.seasons {
        let status = if four_k {
            &mut season.status4k
        } else {
            &mut season.status
        };
        if *status == PROCESSING {
            *status = UNKNOWN;
        }
    }
    after
}

/// The TMDB show of a Sonarr series no title has yet, by its TVDB id
/// `tvdb`.
///
/// TMDB's find by TVDB id (`find`) comes first, as requests resolve a
/// series that way and a second title for the same TVDB id would split the
/// series in two. Only when TMDB answers but finds no show is the `tmdbId`
/// Sonarr knows it by (`sonarr`) used, and only if that show doesn't name
/// another TVDB id. TMDB failing skips the series this run (`by_id` shows
/// a TMDB id).
async fn new_show<F, FF, I, IF>(find: F, tvdb: i64, sonarr: Option<i64>, by_id: I) -> Result<Value>
where
    F: FnOnce() -> FF,
    FF: Future<Output = Result<Option<i64>>>,
    I: FnOnce(i64) -> IF,
    IF: Future<Output = Result<Value>>,
{
    const CONTEXT: &str = "[TMDB] Failed to get TV show using the external TVDB ID";
    if let Some(id) = find().await.context(CONTEXT)? {
        return by_id(id).await.context(CONTEXT);
    }
    let Some(id) = sonarr else {
        return Err(anyhow!("No show returned from API for ID {tvdb}").context(CONTEXT));
    };
    tracing::debug!("TMDB finds no show for TVDB ID {tvdb}; using Sonarr's TMDB ID {id}");
    let show = by_id(id).await?;
    let named = show
        .pointer("/external_ids/tvdb_id")
        .and_then(Value::as_i64)
        .filter(|other| *other > 0 && *other != tvdb);
    if let Some(other) = named {
        return Err(anyhow!(
            "Sonarr's TMDB ID {id} is TMDB's show of TVDB ID {other}, not {tvdb}"
        ));
    }
    Ok(show)
}

/// Approved seasons still awaited for this copy of the show.
async fn requested_seasons(db: &Db, tmdb_id: i64, slot: Slot) -> Result<BTreeSet<i64>> {
    let rows = db
        .rows(
            &format!(
                r#"SELECT DISTINCT CAST(s."seasonNumber" AS BIGINT) AS "season" FROM "season_request" s INNER JOIN "media_request" r ON r."id" = s."requestId" INNER JOIN "media" m ON m."id" = r."mediaId" WHERE m."mediaType" = 'tv' AND m."tmdbId" = ?1 AND r."status" = ?2 AND s."status" = ?2 AND {}"#,
                slot.sql("r")
            ),
            &[Bind::Int(tmdb_id), Bind::Int(APPROVED)],
        )
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| r.get("season").and_then(Value::as_i64))
        .collect())
}

/// The seasons with episodes that approved requests of one slot still wait
/// for, without those Watch Ahead found unmonitored in Sonarr.
async fn requested_episode_seasons(db: &Db, tmdb_id: i64, slot: Slot) -> Result<BTreeSet<i64>> {
    let rows = db
        .rows(
            &format!(
                r#"SELECT DISTINCT CAST(e."seasonNumber" AS BIGINT) AS "season" FROM "episode_request" e INNER JOIN "media_request" r ON r."id" = e."requestId" INNER JOIN "media" m ON m."id" = r."mediaId" WHERE m."mediaType" = 'tv' AND m."tmdbId" = ?1 AND r."status" = ?2 AND e."status" = ?2 AND e."unmonitoredAt" IS NULL AND {}"#,
                slot.sql("r")
            ),
            &[Bind::Int(tmdb_id), Bind::Int(APPROVED)],
        )
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| r.get("season").and_then(Value::as_i64))
        .collect())
}

/// The `tmdbId` Sonarr knows a series by; Sonarr sends 0 for none, and
/// older Sonarrs nothing.
fn sonarr_tmdb_id(series: &Value) -> Option<i64> {
    series
        .get("tmdbId")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
}

/// Whether Sonarr lists this season without `monitoredEpisodeCount`
/// (Sonarr 4 and older).
fn lacks_monitored_count(season: &Value) -> bool {
    season
        .pointer("/statistics/monitoredEpisodeCount")
        .is_none()
}

/// The seasons `processSonarrSeries` builds from the provider's seasons and
/// Sonarr's (seasons Sonarr doesn't list count as unmonitored and empty).
/// A season without files is processing while it is monitored, or, on
/// Sonarr 5, while any of its episodes is. Sonarr 4 doesn't count those, so
/// there a season with open episode requests (`requested`) is wanted.
fn sonarr_seasons(
    provider: &[(i64, i64)],
    sonarr: &[Value],
    four_k: bool,
    requested: &BTreeSet<i64>,
) -> Vec<ProcessableSeason> {
    provider
        .iter()
        .map(|&(number, episode_count)| {
            let found = sonarr
                .iter()
                .find(|s| s.get("seasonNumber").and_then(Value::as_i64) == Some(number));
            let (monitored, files, total) = found.map_or((false, 0, episode_count), |s| {
                let stats = s.get("statistics");
                let n = |key: &str| {
                    stats
                        .and_then(|st| st.get(key))
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                };
                // Sonarr 5 counts the season's monitored episodes: a
                // season whose own flag is off (Watch Ahead monitors
                // single episodes) is still wanted when one is.
                (
                    js_truthy(s.get("monitored"))
                        || n("monitoredEpisodeCount") > 0
                        || (lacks_monitored_count(s) && requested.contains(&number)),
                    n("episodeFileCount"),
                    n("totalEpisodeCount"),
                )
            });
            ProcessableSeason {
                season_number: number,
                total_episodes: total,
                episodes: if four_k { 0 } else { files },
                episodes4k: if four_k { files } else { 0 },
                is4k_override: four_k,
                processing: monitored && files == 0,
                named: false,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SeasonRow;
    use crate::jobs::scanbase::ARR_SCANS;
    use serde_json::json;

    #[test]
    fn cleanup_needs_every_server() {
        let servers = [
            json!({ "is4k": false, "syncEnabled": true }),
            json!({ "is4k": false, "syncEnabled": false }),
        ];
        assert_eq!(
            cleanup_flags(&servers, false, &[(true, false), (false, false)]),
            Cleanup::default(),
            "a standard server with sync disabled skips cleanup"
        );
        let servers = [
            json!({ "is4k": false, "syncEnabled": true }),
            json!({ "is4k": true, "syncEnabled": true }),
        ];
        assert_eq!(
            cleanup_flags(&servers, true, &[(true, false), (true, false)]),
            Cleanup {
                standard: true,
                uhd: true
            },
            "both qualities"
        );
        assert_eq!(
            cleanup_flags(&servers, true, &[(true, true), (true, false)]),
            Cleanup {
                standard: false,
                uhd: true
            },
            "an empty list skips its quality"
        );
        assert_eq!(
            cleanup_flags(&servers, false, &[(true, false), (true, false)]),
            Cleanup {
                standard: true,
                uhd: false
            },
            "without 4K detection every server is standard"
        );
    }

    #[test]
    fn cleanup_skips_a_quality_with_a_failed_server() {
        let servers = [
            json!({ "is4k": false, "syncEnabled": true }),
            json!({ "is4k": false, "syncEnabled": true }),
            json!({ "is4k": true, "syncEnabled": true }),
        ];
        assert_eq!(
            cleanup_flags(
                &servers,
                true,
                &[(false, false), (true, false), (true, false)]
            ),
            Cleanup {
                standard: false,
                uhd: true
            },
            "only the other quality is cleaned up"
        );
    }

    fn radarr(port: u16, id: i64, base: &str) -> Value {
        json!({
            "id": id, "name": format!("Radarr {id}"), "hostname": "127.0.0.1", "port": port,
            "apiKey": "key", "useSsl": false, "baseUrl": base, "is4k": false, "syncEnabled": true,
        })
    }

    const REQUESTED_MOVIES: [&str; 2] = [
        r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (1, 'movie', 7101, 3), (2, 'movie', 7102, 3), (3, 'movie', 7103, 3)"#,
        r#"INSERT INTO "media_request" ("id", "status", "type", "is4k", "mediaId", "requestedById") VALUES (1, 2, 'movie', 0, 1, 1), (2, 2, 'movie', 0, 2, 1), (3, 2, 'movie', 0, 3, 1)"#,
    ];

    fn remember_movies() {
        for id in [7101, 7102, 7103] {
            crate::tmdb::remember_title_for_tests(
                "movie",
                id,
                "en",
                json!({ "id": id, "title": "Movie", "release_date": "2011-04-17" }),
            );
        }
    }

    #[tokio::test]
    async fn sonarr_preserves_approved_request_until_season_is_listed() -> Result<()> {
        use crate::dbtx::scratch::ints;
        use crate::jobs::availability_sync::tests::{harness, serve, ADMIN};
        use crate::lifecycle::DECLINED;

        let _run = ARR_SCANS.lock().await;
        for id in [71121, 71122, 71123] {
            let show = json!({
                "id": id, "name": "Upcoming", "external_ids": {"tvdb_id": id},
                "seasons": [{"season_number": 1, "episode_count": 0, "air_date": "2999-01-01"}, {"season_number": 2, "episode_count": 0}]
            });
            crate::tmdb::remember_title_for_tests("tv", id, "en", show.clone());
            crate::tmdb::remember_scan_for_tests(
                &format!("/tv/{id}"),
                &[
                    ("language", "en"),
                    ("append_to_response", "keywords,external_ids"),
                ],
                show,
            );
        }
        let port = serve(vec![("/api/v3/series", 200, r#"[
            {"id":1,"tvdbId":71121,"monitored":true,"seasons":[]},
            {"id":2,"tvdbId":71122,"monitored":true,"seasons":[{"seasonNumber":1,"monitored":false}]},
            {"id":3,"tvdbId":71123,"monitored":false,"seasons":[]}
        ]"#)]).await?;
        let h = harness(
            "sonarr-upcoming",
            json!({"sonarr": [radarr(port, 0, "")]}),
            &[
                ADMIN,
                r#"INSERT INTO "media" ("id","mediaType","tmdbId","tvdbId","status") VALUES (1,'tv',71121,71121,3),(2,'tv',71122,71122,3),(3,'tv',71123,71123,3)"#,
                r#"INSERT INTO "media_request" ("id","status","type","mediaId","requestedById") VALUES (1,2,'tv',1,1),(2,2,'tv',2,1),(3,2,'tv',3,1)"#,
                r#"INSERT INTO "season_request" ("seasonNumber","status","requestId") VALUES (1,2,1),(1,2,2),(1,2,3)"#,
            ],
        ).await?;
        run_sonarr(&h.job).await?;
        let db = &h.scratch.db;
        assert!(
            requested_seasons(db, 71121, Slot::Uhd).await?.is_empty(),
            "an HD request does not protect a 4K season"
        );
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media_request" ORDER BY "id""#).await?,
            [APPROVED, DECLINED, DECLINED],
            "only the monitored series with an unlisted season should stay approved"
        );
        assert_eq!(
            ints(
                db,
                r#"SELECT "status" FROM "season" WHERE "mediaId" = 1 ORDER BY "seasonNumber""#
            )
            .await?,
            [PROCESSING, UNKNOWN],
            "only the requested season should be processing"
        );
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media" WHERE "id" = 1"#).await?,
            [PROCESSING],
            "the approved series should still be processing"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_reset_asks_the_server_again() -> Result<()> {
        use crate::jobs::availability_sync::tests::{harness, serve, ADMIN};
        let _run = ARR_SCANS.lock().await;
        remember_movies();
        // The list says all three are abandoned; since then 7101 was
        // monitored again, and 7103 can't be asked about.
        let port = serve(vec![
            (
                "tmdbId=7101",
                200,
                r#"[{"id":1,"tmdbId":7101,"monitored":true,"hasFile":false}]"#,
            ),
            (
                "tmdbId=7102",
                200,
                r#"[{"id":2,"tmdbId":7102,"monitored":false,"hasFile":false}]"#,
            ),
            ("tmdbId=7103", 503, "{}"),
            (
                "/api/v3/movie",
                200,
                r#"[{"id":1,"tmdbId":7101,"monitored":false,"hasFile":false},{"id":2,"tmdbId":7102,"monitored":false,"hasFile":false},{"id":3,"tmdbId":7103,"monitored":false,"hasFile":false}]"#,
            ),
        ])
        .await?;
        let [media, requests] = REQUESTED_MOVIES;
        let h = harness(
            "radarr-stale-list",
            json!({ "radarr": [radarr(port, 0, "")] }),
            &[ADMIN, media, requests],
        )
        .await?;
        run_radarr(&h.job).await?;
        let db = &h.scratch.db;
        assert_eq!(
            crate::dbtx::scratch::ints(db, r#"SELECT "status" FROM "media" ORDER BY "id""#).await?,
            [PROCESSING, UNKNOWN, PROCESSING],
            "only the one still abandoned is reset"
        );
        assert_eq!(
            crate::dbtx::scratch::ints(db, r#"SELECT "status" FROM "media_request" ORDER BY "id""#)
                .await?,
            [APPROVED, 3, APPROVED],
            "and only its request declined"
        );
        Ok(())
    }

    const ABANDONED_MOVIES: &str = r#"[{"id":1,"tmdbId":7101,"monitored":false,"hasFile":false},{"id":2,"tmdbId":7102,"monitored":false,"hasFile":false},{"id":3,"tmdbId":7103,"monitored":false,"hasFile":false}]"#;

    #[tokio::test]
    async fn a_silent_server_is_not_asked_about_every_title() -> Result<()> {
        use crate::jobs::availability_sync::tests::{harness, serve, ADMIN};
        let _run = ARR_SCANS.lock().await;
        remember_movies();
        // The others would be reset if they were asked about.
        let port = serve(vec![
            ("tmdbId=7101", 0, ""),
            ("/api/v3/movie", 200, ABANDONED_MOVIES),
        ])
        .await?;
        let [media, requests] = REQUESTED_MOVIES;
        let h = harness(
            "radarr-silent-server",
            json!({
                "network": { "apiRequestTimeout": 2000 },
                "radarr": [radarr(port, 0, "")],
            }),
            &[ADMIN, media, requests],
        )
        .await?;
        run_radarr(&h.job).await?;
        assert_eq!(
            crate::dbtx::scratch::ints(
                &h.scratch.db,
                r#"SELECT "status" FROM "media" ORDER BY "id""#
            )
            .await?,
            [PROCESSING, PROCESSING, PROCESSING],
            "the rest wait for the next scan"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_cancel_stops_the_recheck() -> Result<()> {
        use crate::jobs::availability_sync::tests::{harness, serve, ADMIN};
        use std::time::Duration;
        const STATUSES: &str = r#"SELECT "status" FROM "media" ORDER BY "id""#;
        let _run = ARR_SCANS.lock().await;
        remember_movies();
        // 7101 is confirmed as abandoned, 7102 was downloaded since, and the
        // question about 7103 is never answered.
        let port = serve(vec![
            (
                "tmdbId=7102",
                200,
                r#"[{"id":2,"tmdbId":7102,"monitored":true,"hasFile":true}]"#,
            ),
            ("tmdbId=7103", 0, ""),
            ("/api/v3/movie", 200, ABANDONED_MOVIES),
        ])
        .await?;
        let [media, requests] = REQUESTED_MOVIES;
        let h = harness(
            "radarr-cancelled-recheck",
            json!({
                "network": { "apiRequestTimeout": 0 },
                "radarr": [radarr(port, 0, "")],
            }),
            &[ADMIN, media, requests],
        )
        .await?;
        let db = &h.scratch.db;
        let cancel = async {
            while crate::dbtx::scratch::ints(db, STATUSES).await?.get(1) == Some(&PROCESSING) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            h.job.cancel();
            anyhow::Ok(())
        };
        let both = async { tokio::join!(run_radarr(&h.job), cancel) };
        let (ran, cancelled) = tokio::time::timeout(Duration::from_mins(1), both).await?;
        ran.and(cancelled)?;
        assert_eq!(
            crate::dbtx::scratch::ints(db, STATUSES).await?,
            [PROCESSING, 5, PROCESSING],
            "nothing is reset after the cancel"
        );
        assert_eq!(
            crate::dbtx::scratch::ints(
                db,
                r#"SELECT "status" FROM "media_request" WHERE "mediaId" <> 2 ORDER BY "id""#
            )
            .await?,
            [APPROVED, APPROVED],
            "and no request declined"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_server_does_not_stop_the_next() -> Result<()> {
        use crate::jobs::availability_sync::tests::{harness, serve, ADMIN};
        let _run = ARR_SCANS.lock().await;
        remember_movies();
        // 7101 is downloaded on the second server, 7102 is abandoned there
        // and 7103 isn't on it: the first server might have both.
        let port = serve(vec![
            ("/down/api/v3/movie", 503, "{}"),
            (
                "/api/v3/movie",
                200,
                r#"[{"id":1,"tmdbId":7101,"monitored":true,"hasFile":true},{"id":2,"tmdbId":7102,"monitored":false,"hasFile":false}]"#,
            ),
        ])
        .await?;
        let [media, requests] = REQUESTED_MOVIES;
        let h = harness(
            "radarr-failed-server",
            json!({ "radarr": [radarr(port, 0, "/down"), radarr(port, 1, "")] }),
            &[ADMIN, media, requests],
        )
        .await?;
        run_radarr(&h.job).await?;
        let db = &h.scratch.db;
        assert_eq!(
            crate::dbtx::scratch::ints(db, r#"SELECT "status" FROM "media" ORDER BY "id""#).await?,
            [5, PROCESSING, PROCESSING],
            "the download is seen, nothing is reset"
        );
        assert_eq!(
            crate::dbtx::scratch::ints(
                db,
                r#"SELECT "status" FROM "media_request" WHERE "mediaId" <> 1 ORDER BY "id""#
            )
            .await?,
            [APPROVED, APPROVED],
            "no request is declined"
        );
        Ok(())
    }

    #[test]
    fn only_titles_no_server_pursues_are_abandoned() {
        let mut pursued = Pursued::default();
        pursued.processing.insert((10, false), HashSet::from([1]));
        assert!(!pursued.abandoned(true, 10, false, None), "still pursued");
        assert!(!pursued.abandoned(true, 10, false, Some(1)), "season 1 too");
        assert!(pursued.abandoned(true, 10, false, Some(2)), "not season 2");
        assert!(pursued.abandoned(true, 10, true, None), "nor in 4K");
        assert!(
            !pursued.abandoned(false, 20, false, None),
            "an incomplete scan"
        );
        pursued.tmdb_by_tvdb.insert(7, 20);
        pursued.failed.insert((7, false));
        assert!(
            !pursued.abandoned(true, 20, false, None),
            "a server failed on it"
        );
        assert!(
            pursued.abandoned(true, 20, true, None),
            "in the other quality"
        );
        pursued.unconfirmed.insert((20, true));
        assert!(
            !pursued.abandoned(true, 20, true, None),
            "a server couldn't be asked again"
        );
    }

    #[test]
    fn unique_and_orphaned() {
        let servers = [
            json!({ "hostname": "a", "port": 1, "id": 0 }),
            json!({ "hostname": "a", "port": 1, "id": 1 }),
            json!({ "hostname": "a", "port": 2, "id": 2 }),
        ];
        assert_eq!(unique_servers(&servers).len(), 2, "same host and port");
        let media = MediaRow {
            status: PROCESSING,
            status4k: PROCESSING,
            seasons: vec![
                SeasonRow {
                    season_number: 1,
                    status: PROCESSING,
                    status4k: PROCESSING,
                    ..SeasonRow::default()
                },
                SeasonRow {
                    season_number: 2,
                    status: 5,
                    status4k: PROCESSING,
                    ..SeasonRow::default()
                },
            ],
            ..MediaRow::default()
        };
        let after = orphaned(&media, false);
        assert_eq!(
            (after.status, after.status4k),
            (UNKNOWN, PROCESSING),
            "only standard"
        );
        assert_eq!(
            after.seasons.iter().map(|s| s.status).collect::<Vec<_>>(),
            vec![UNKNOWN, 5],
            "only processing seasons reset"
        );
    }

    #[tokio::test]
    async fn new_shows_are_found_by_tvdb_id_first() -> Result<()> {
        use std::cell::Cell;
        let show =
            |id: i64, tvdb: Option<i64>| json!({ "id": id, "external_ids": { "tvdb_id": tvdb } });
        let asked: Cell<Option<i64>> = Cell::new(None);
        let by_id = |id: i64| {
            asked.set(Some(id));
            async move { Ok(show(id, Some(81797))) }
        };
        let found = new_show(|| async { Ok(Some(37854)) }, 81797, Some(1), by_id).await?;
        assert_eq!(
            (found.get("id").cloned(), asked.get()),
            (Some(json!(37854)), Some(37854)),
            "TMDB's find by TVDB id, as requests resolve it; Sonarr's id unused"
        );
        let found = new_show(
            || async { Ok(None) },
            81797,
            Some(37854),
            |id| async move { Ok(show(id, Some(81797))) },
        )
        .await?;
        assert_eq!(
            found.get("id"),
            Some(&json!(37854)),
            "Sonarr's id when TMDB finds nothing"
        );
        let unnamed = new_show(
            || async { Ok(None) },
            81797,
            Some(37854),
            |id| async move { Ok(show(id, None)) },
        )
        .await;
        assert!(unnamed.is_ok(), "a show without a TVDB id is taken");
        let other = new_show(
            || async { Ok(None) },
            81797,
            Some(5),
            |id| async move { Ok(show(id, Some(12))) },
        )
        .await;
        assert!(
            other.is_err_and(|e| format!("{e:#}").contains("TVDB ID 12, not 81797")),
            "another series' show is refused"
        );
        let asked: Cell<Option<i64>> = Cell::new(None);
        let down = new_show(
            || async { Err(anyhow!("TMDB down")) },
            81797,
            Some(5),
            |id| {
                asked.set(Some(id));
                async move { Ok(show(id, Some(81797))) }
            },
        )
        .await;
        assert!(
            down.is_err() && asked.get().is_none(),
            "TMDB failing skips the series; no fallback"
        );
        let none = new_show(
            || async { Ok(None) },
            81797,
            None,
            |id| async move { Ok(show(id, None)) },
        )
        .await;
        assert!(
            none.is_err_and(|e| format!("{e:#}").contains("No show returned from API for ID 81797")),
            "no fallback without Sonarr's id"
        );
        assert_eq!(
            sonarr_tmdb_id(&json!({ "tvdbId": 81797, "tmdbId": 37854 })),
            Some(37854),
            "Sonarr's id"
        );
        assert_eq!(sonarr_tmdb_id(&json!({ "tmdbId": 0 })), None, "0 is none");
        assert_eq!(
            sonarr_tmdb_id(&json!({ "tvdbId": 1 })),
            None,
            "an older Sonarr"
        );
        Ok(())
    }

    #[test]
    fn aired_season_counts_for_another_order() {
        use crate::jobs::episode_request_sync::CatalogEpisode;
        let ep = |tvdb_id: i64, season: i64, episode: i64| CatalogEpisode {
            tvdb_id,
            season,
            episode,
            title: String::new(),
            air_date: None,
        };
        // Aired: S1 = 11, 12; S2 = 21, 22. DVD order: one season of all four,
        // where Sonarr's season 2 would be an unrelated, empty one.
        let catalog = [ep(11, 1, 1), ep(12, 1, 2), ep(21, 2, 1), ep(22, 2, 2)];
        let dvd = [
            json!({"id": 1, "tvdbId": 12, "seasonNumber": 1, "episodeNumber": 1, "hasFile": true, "monitored": true}),
            json!({"id": 2, "tvdbId": 11, "seasonNumber": 1, "episodeNumber": 2, "hasFile": true, "monitored": true}),
            json!({"id": 3, "tvdbId": 21, "seasonNumber": 1, "episodeNumber": 3, "hasFile": false, "monitored": true}),
            json!({"id": 4, "tvdbId": 22, "seasonNumber": 1, "episodeNumber": 4, "hasFile": false, "monitored": true}),
        ];
        let aired = crate::episodeorder::aired_seasons(&catalog, &dvd);
        let seasons = sonarr_seasons(&[(1, 2), (2, 2)], &aired, false, &BTreeSet::new());
        assert_eq!(
            seasons,
            vec![
                ProcessableSeason {
                    season_number: 1,
                    total_episodes: 2,
                    episodes: 2,
                    ..ProcessableSeason::default()
                },
                ProcessableSeason {
                    season_number: 2,
                    total_episodes: 2,
                    processing: true,
                    ..ProcessableSeason::default()
                }
            ],
            "aired season 1 is downloaded, season 2 is wanted"
        );
    }

    #[test]
    fn sonarr_season_counts() {
        let sonarr = [json!({
            "seasonNumber": 1,
            "monitored": true,
            "statistics": { "episodeFileCount": 0, "totalEpisodeCount": 8 }
        })];
        let seasons = sonarr_seasons(&[(1, 10), (2, 6)], &sonarr, false, &BTreeSet::new());
        assert_eq!(
            seasons,
            vec![
                ProcessableSeason {
                    season_number: 1,
                    total_episodes: 8,
                    processing: true,
                    ..ProcessableSeason::default()
                },
                ProcessableSeason {
                    season_number: 2,
                    total_episodes: 6,
                    ..ProcessableSeason::default()
                }
            ],
            "Sonarr's totals, missing seasons unmonitored"
        );
    }

    #[tokio::test]
    async fn seasons_waiting_for_requested_episodes() -> Result<()> {
        let scratch = crate::dbtx::scratch::sqlite("arrscan-episodes").await?;
        let db = &scratch.db;
        crate::dbtx::scratch::run(
            db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (1, 'owner@example.test', '', 2)"#,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (1, 'tv', 1399, 3)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "is4k", "mediaId", "requestedById", "episodeSelectionType") VALUES (1, 2, 'tv', 0, 1, 1, 'watchAhead'), (2, 3, 'tv', 0, 1, 1, 'range'), (3, 2, 'tv', 1, 1, 1, 'range')"#,
                r#"INSERT INTO "episode_request" ("tvdbId", "seasonNumber", "episodeNumber", "status", "requestId") VALUES (1, 1, 1, 5, 1), (2, 2, 1, 2, 1), (3, 2, 2, 2, 1), (4, 3, 1, 2, 2), (5, 4, 1, 2, 3)"#,
                r#"INSERT INTO "episode_request" ("tvdbId", "seasonNumber", "episodeNumber", "status", "requestId", "unmonitoredAt") VALUES (6, 5, 1, 2, 1, '2026-12-01 00:00:00')"#,
            ],
        )
        .await?;
        assert_eq!(
            requested_episode_seasons(db, 1399, Slot::Standard).await?,
            BTreeSet::from([2]),
            "not a finished or unmonitored episode, a declined request or the 4K one"
        );
        assert_eq!(
            requested_episode_seasons(db, 1399, Slot::Uhd).await?,
            BTreeSet::from([4]),
            "the 4K request"
        );
        assert_eq!(
            requested_episode_seasons(db, 1399, Slot::Service(2)).await?,
            BTreeSet::new(),
            "a labelled server's season doesn't wait for the default copy's episodes"
        );
        Ok(())
    }

    #[test]
    fn sonarr5_monitored_episodes_make_a_season_processing() {
        let sonarr = [
            json!({
                "seasonNumber": 1, "monitored": false,
                "statistics": { "episodeFileCount": 0, "totalEpisodeCount": 8, "monitoredEpisodeCount": 2 }
            }),
            json!({
                "seasonNumber": 2, "monitored": false,
                "statistics": { "episodeFileCount": 0, "totalEpisodeCount": 6, "monitoredEpisodeCount": 0 }
            }),
            json!({
                "seasonNumber": 3, "monitored": false,
                "statistics": { "episodeFileCount": 0, "totalEpisodeCount": 4 }
            }),
        ];
        let processing = |requested: &[i64]| -> Vec<bool> {
            let requested = requested.iter().copied().collect();
            sonarr_seasons(&[(1, 8), (2, 6), (3, 4)], &sonarr, false, &requested)
                .iter()
                .map(|s| s.processing)
                .collect()
        };
        assert_eq!(
            processing(&[]),
            vec![true, false, false],
            "a Watch Ahead season is wanted; Sonarr 4 (no count) keeps the season flag"
        );
        assert_eq!(
            processing(&[2, 3]),
            vec![true, false, true],
            "open episode requests count only where Sonarr sends no count"
        );
    }
}
