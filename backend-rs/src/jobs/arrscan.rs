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

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Mutex;

use anyhow::{anyhow, Context, Result};
use serde_json::Value;

use super::scanbase::{array_of, js_truthy, str_of, uniq_with, Kind, Scan, PROCESSING, UNKNOWN};
use super::scanmedia::{MovieOpts, ProcessableSeason, ShowOpts};
use super::scantmdb::{provider_show, seasons_of, tv_for_scan, tvdb_show_id};
use super::JobCtx;
use crate::db::{Bind, MediaRow};
use crate::media::js_string;
use crate::servarr::api_timeout;
use crate::serviceslot::{default_servers, opted_in};
use crate::settings::Settings;
use crate::sync::lock;
use crate::typeorm::strict_eq;

/// `radarrScanner`.
pub static RADARR: Kind = Kind::server("radarr-scan", "Radarr Scan");
/// `sonarrScanner`.
pub static SONARR: Kind = Kind::server("sonarr-scan", "Sonarr Scan");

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
/// cleaned up when one of its servers was scanned, all of them have sync
/// enabled, and none returned an empty list. `scanned` holds, per server,
/// whether it was scanned and returned nothing.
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
    let all_synced = |four_k: bool| {
        servers
            .iter()
            .filter(|s| is_4k(s) == four_k)
            .all(|s| js_truthy(s.get("syncEnabled")))
    };
    Cleanup {
        standard: flags.standard && all_synced(false) && !empty.standard,
        uhd: flags.uhd && all_synced(true) && !empty.uhd,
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
        complete && !failed && !still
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
        let answer = job
            .state
            .servarr
            .call(
                server,
                reqwest::Method::GET,
                path,
                query,
                None,
                api_timeout(&job.settings),
            )
            .await?;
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
            let items = self.call(&server, path, &[]).await.context(what)?;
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
                match this.arr {
                    Arr::Radarr => this.process_movie(server, &item).await,
                    Arr::Sonarr => this.process_series(server, &item).await,
                }
            })
            .await?;
        }
        let flags = cleanup_flags(&self.servers, self.enable4k(), &results);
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
        let (seasons, _) = self
            .series_seasons(server, series, tvdb, show, four_k)
            .await?;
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
        show: Value,
        four_k: bool,
    ) -> Result<(Vec<ProcessableSeason>, Vec<ProcessableSeason>)> {
        let job = self.scan.job;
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
        let seasons = sonarr_seasons(&seasons_of(&show, specials), sonarr, four_k);
        let listed: Vec<(i64, i64)> = sonarr
            .iter()
            .filter_map(|s| Some((s.get("seasonNumber")?.as_i64()?, 0)))
            .collect();
        Ok((seasons, sonarr_seasons(&listed, sonarr, four_k)))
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
        let (path, key) = match self.arr {
            Arr::Radarr => ("/movie", "tmdbId"),
            Arr::Sonarr => ("/series", "tvdbId"),
        };
        let items = self.call(server, path, &[(key, id.to_string())]).await?;
        Ok(items
            .into_iter()
            .find(|i| i.get(key).and_then(Value::as_i64) == Some(id)))
    }

    /// `existsInAnyServer(id, is4k)`, asked of `servers`. One that can't be
    /// asked counts as having the title.
    async fn exists_in(&self, servers: impl Iterator<Item = &Value> + Send, id: i64) -> bool {
        let noun = match self.arr {
            Arr::Radarr => "movie",
            Arr::Sonarr => "series",
        };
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

/// The `tmdbId` Sonarr knows a series by; Sonarr sends 0 for none, and
/// older Sonarrs nothing.
fn sonarr_tmdb_id(series: &Value) -> Option<i64> {
    series
        .get("tmdbId")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
}

/// The seasons `processSonarrSeries` builds from the provider's seasons and
/// Sonarr's (seasons Sonarr doesn't list count as unmonitored and empty).
/// A season without files is processing while it is monitored, or, on
/// Sonarr 5, while any of its episodes is.
fn sonarr_seasons(
    provider: &[(i64, i64)],
    sonarr: &[Value],
    four_k: bool,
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
                    js_truthy(s.get("monitored")) || n("monitoredEpisodeCount") > 0,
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
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SeasonRow;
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
        let seasons = sonarr_seasons(&[(1, 2), (2, 2)], &aired, false);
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
        let seasons = sonarr_seasons(&[(1, 10), (2, 6)], &sonarr, false);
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
        let processing: Vec<bool> = sonarr_seasons(&[(1, 8), (2, 6), (3, 4)], &sonarr, false)
            .iter()
            .map(|s| s.processing)
            .collect();
        assert_eq!(
            processing,
            vec![true, false, false],
            "a Watch Ahead season is wanted; Sonarr 4 (no count) keeps the season flag"
        );
    }
}
