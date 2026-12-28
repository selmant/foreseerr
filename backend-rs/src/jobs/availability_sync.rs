//! `availability-sync`: `server/lib/availabilitySync.ts`.
//!
//! Every title marked available (or with an available season) is looked up
//! in Radarr/Sonarr and the media server; what can no longer be found is
//! marked deleted. The saves go through `routes::mediasave`, which runs
//! `MediaSubscriber`'s request completion.
//!
//! Like Node's `find`, a title's eager seasons are only those whose joined
//! row passed the availability filter, and the save detaches the rest
//! (`TypeORM`'s orphan handling sets their `mediaId` to null).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use reqwest::Method;
use serde_json::{Map, Value};

use super::scanbase::SERVER_TIMEOUT;
use super::syncutil::{http_status, int, text};
use super::JobCtx;
use crate::db::{Bind, Db, MediaRow, SeasonRow};
use crate::jellyfin::{hostname, Item, JellyfinClient, JfError, LIBRARY_TIMEOUT};
use crate::lifecycle::{Lc, APPROVED};
use crate::routes::mediasave::{self, MediaEdit};
use crate::serviceslot::{default_servers, Slot};
use crate::settings::public::truthy;

mod named;

const PAGE_SIZE: i64 = 50;
/// `MediaStatus`.
const PARTIAL: i64 = 4;
const AVAILABLE: i64 = 5;
const DELETED: i64 = 7;
/// `MediaServerType`.
const PLEX: i64 = 1;
const JELLYFIN: i64 = 2;
const EMBY: i64 = 3;

static RUNNING: AtomicBool = AtomicBool::new(false);

/// `availabilitySync.running`.
#[must_use]
pub fn running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

const fn available_or_partial(status: i64) -> bool {
    status == AVAILABLE || status == PARTIAL
}

const fn season_status(season: &SeasonRow, four_k: bool) -> i64 {
    if four_k {
        season.status4k
    } else {
        season.status
    }
}

const fn media_status(media: &MediaRow, four_k: bool) -> i64 {
    if four_k {
        media.status4k
    } else {
        media.status
    }
}

/// `PlexAPI` for the admin's token.
struct Plex {
    job: JobCtx,
    http: reqwest::Client,
    base: String,
    token: String,
    client_id: String,
}

/// A failed call: `true` when the message would contain `404`.
struct CallError {
    not_found: bool,
    message: String,
}

impl Plex {
    async fn get(&self, path: &str) -> Result<Value, CallError> {
        let answer = self.job.unless_cancelled(self.fetch(path)).await;
        answer.unwrap_or_else(|| {
            Err(CallError {
                not_found: false,
                message: String::from("Job aborted"),
            })
        })
    }

    async fn fetch(&self, path: &str) -> Result<Value, CallError> {
        let response = self
            .http
            .get(format!("{}{path}", self.base))
            .header("X-Plex-Token", &self.token)
            .header("X-Plex-Client-Identifier", &self.client_id)
            .header("X-Plex-Product", "Foreseerr")
            .header("X-Plex-Device-Name", "Foreseerr")
            .header("X-Plex-Platform", "Foreseerr")
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .timeout(SERVER_TIMEOUT)
            .send()
            .await
            .map_err(|e| CallError {
                not_found: false,
                message: crate::outbound::describe(&e),
            })?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            return Err(CallError {
                not_found: status == 404,
                message: format!("Request failed with status code {status}"),
            });
        }
        let bytes = response.bytes().await.map_err(|e| CallError {
            not_found: false,
            message: crate::outbound::describe(&e),
        })?;
        Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// `getMetadata(key)`: `MediaContainer.Metadata[0]`.
    async fn metadata(&self, key: &str) -> Result<Option<Value>, CallError> {
        let body = self.get(&format!("/library/metadata/{key}")).await?;
        match body.pointer("/MediaContainer/Metadata") {
            Some(Value::Array(items)) => Ok(items.first().cloned()),
            _ => Err(CallError {
                not_found: false,
                message: String::from("0 is missing"),
            }),
        }
    }

    /// `getChildrenMetadata(key)`: `MediaContainer.Metadata`. Plex leaves
    /// `Metadata` out of an empty container, so that is an empty list;
    /// `None` is a `Metadata` that isn't a list, which says nothing.
    async fn children(&self, key: &str) -> Result<Option<Vec<Value>>, CallError> {
        let body = self
            .get(&format!("/library/metadata/{key}/children"))
            .await?;
        match body.get("MediaContainer") {
            Some(Value::Object(c)) => Ok(match c.get("Metadata") {
                None => Some(Vec::new()),
                Some(Value::Array(items)) => Some(items.clone()),
                Some(_) => None,
            }),
            _ => Err(CallError {
                not_found: false,
                message: String::from("Metadata is missing"),
            }),
        }
    }
}

fn widths(item: &Value) -> Vec<f64> {
    item.get("Media")
        .and_then(Value::as_array)
        .map(|m| {
            m.iter()
                .map(|v| v.get("width").and_then(Value::as_f64).unwrap_or(0.0))
                .collect()
        })
        .unwrap_or_default()
}

fn plex_key(v: Option<&Value>) -> String {
    crate::media::js_string(v).into_owned()
}

/// `plexEpisodeExistsCache`'s key for a Plex season and quality.
fn episode_cache_key(season_key: &str, four_k: bool) -> String {
    format!("{}-{season_key}", if four_k { "4k" } else { "std" })
}

/// What a Plex rating key turned out to be (`probePlexRatingKey`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    Exists,
    /// Plex answered 404.
    Missing,
    /// Not verified: a failure, or an empty answer.
    Error,
}

/// What a lookup in Jellyfin found.
struct InJellyfin {
    exists: bool,
    /// The available seasons that exist, `None` when they couldn't be
    /// checked.
    seasons: Option<Vec<(i64, bool)>>,
    /// See [`named::Found`].
    short: Vec<(i64, i64)>,
}

impl InJellyfin {
    const fn new(exists: bool, seasons: Option<Vec<(i64, bool)>>) -> Self {
        Self {
            exists,
            seasons,
            short: Vec::new(),
        }
    }
}

/// One run's state (`AvailabilitySync`'s fields).
struct Sync<'a> {
    job: &'a JobCtx,
    lc: Lc,
    server_type: i64,
    plex: Option<Plex>,
    jellyfin: Option<JellyfinClient>,
    radarr: Vec<Value>,
    sonarr: Vec<Value>,
    enable_4k_movie: bool,
    enable_4k_show: bool,
    plex_seasons: HashMap<String, Vec<Value>>,
    /// Per season and quality: (has an episode of it, every episode has a
    /// version to judge by).
    plex_episode_exists: HashMap<String, (bool, bool)>,
    plex_metadata: HashMap<String, Value>,
    plex_probes: HashMap<String, Probe>,
    jellyfin_seasons: HashMap<String, Vec<Item>>,
    jellyfin_episode_exists: HashMap<String, bool>,
    named: named::Named,
    sonarr_seasons: HashMap<String, Value>,
}

/// `availabilitySync.run()`.
///
/// # Errors
///
/// Never: failures are logged as Node logs them.
pub async fn run(job: &JobCtx) -> Result<()> {
    RUNNING.store(true, Ordering::SeqCst);
    let _running = super::Running::new(&RUNNING, job);
    tracing::info!(label = "AvailabilitySync", "Starting availability sync...");
    if let Err(e) = sync(job).await {
        tracing::error!(
            label = "AvailabilitySync",
            error_message = %format!("{e:#}"),
            "Failed to complete availability sync."
        );
    }
    tracing::info!(label = "AvailabilitySync", "Availability sync complete.");
    Ok(())
}

async fn sync(job: &JobCtx) -> Result<()> {
    let settings = &job.settings;
    let server_type = settings
        .get("/main/mediaServerType")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    // `media` holds the ids of the default servers' titles; on a labelled
    // server they are other titles, which would pass for these.
    let radarr = default_servers(settings, "/radarr");
    let sonarr = default_servers(settings, "/sonarr");
    let enable_4k_movie = radarr.iter().any(|r| truthy(r.get("is4k")));
    let enable_4k_show = sonarr.iter().any(|r| truthy(r.get("is4k")));
    let mut s = Sync {
        job,
        lc: Lc {
            state: Arc::clone(&job.state),
            settings: Arc::clone(&job.settings),
        },
        server_type,
        plex: None,
        jellyfin: None,
        enable_4k_movie,
        enable_4k_show,
        radarr,
        sonarr,
        plex_seasons: HashMap::new(),
        plex_episode_exists: HashMap::new(),
        plex_metadata: HashMap::new(),
        plex_probes: HashMap::new(),
        jellyfin_seasons: HashMap::new(),
        jellyfin_episode_exists: HashMap::new(),
        named: named::Named::of(settings, (enable_4k_movie, enable_4k_show)),
        sonarr_seasons: HashMap::new(),
    };
    if !s.connect().await? {
        return Ok(());
    }
    let mut after = 0;
    loop {
        let (last, page) = load_page(&job.state.db, after).await?;
        let Some(last) = last else {
            break;
        };
        after = last;
        for (media, detach) in page {
            if job.cancelled() {
                return Err(anyhow!("Job aborted"));
            }
            if media.media_type == "movie" {
                s.check_movie(media, detach).await;
            } else if media.media_type == "tv" {
                s.check_show(media, detach).await;
            }
        }
    }
    Ok(())
}

/// One page of `loadAvailableMediaPaginated`, the titles after id `after`
/// (keyset paging: the sync's own writes take titles out of the filter,
/// which would shift an offset past ones not checked yet): the last id,
/// `None` when there are no more, and each title with the seasons its
/// `find` loads and the ids of the stored seasons it leaves out.
async fn load_page(db: &Db, after: i64) -> Result<(Option<i64>, Vec<(MediaRow, Vec<i64>)>)> {
    let rows = db
        .rows(
            r#"SELECT DISTINCT CAST("m"."id" AS BIGINT) AS "id" FROM "media" "m" LEFT JOIN "season" "s" ON "s"."mediaId" = "m"."id" WHERE "m"."id" > ?2 AND ("m"."status" IN (5, 4) OR "m"."status4k" IN (5, 4) OR "s"."status" IN (5, 4) OR "s"."status4k" IN (5, 4)) ORDER BY 1 ASC LIMIT ?1"#,
            &[Bind::Int(PAGE_SIZE), Bind::Int(after)],
        )
        .await?;
    let ids: Vec<i64> = rows.iter().filter_map(|r| int(r, "id")).collect();
    let Some(last) = ids.iter().copied().max() else {
        return Ok((None, Vec::new()));
    };
    let mut media = db.media_by_ids(&ids, true).await?;
    media.sort_by_key(|m| m.id);
    let page = media
        .into_iter()
        .map(|mut m| {
            let whole = available_or_partial(m.status) || available_or_partial(m.status4k);
            let mut detach = Vec::new();
            if !whole {
                let (kept, left): (Vec<SeasonRow>, Vec<SeasonRow>) =
                    m.seasons.into_iter().partition(|s| {
                        available_or_partial(s.status) || available_or_partial(s.status4k)
                    });
                detach = left.iter().map(|s| s.id).collect();
                m.seasons = kept;
            }
            m.seasons.sort_by_key(|s| s.id);
            (m, detach)
        })
        .collect();
    Ok((Some(last), page))
}

impl Sync<'_> {
    /// The media server client for the admin; `false` when the sync stops.
    async fn connect(&mut self) -> Result<bool> {
        let db = &self.job.state.db;
        let admin = db
            .rows(
                r#"SELECT "plexToken", "jellyfinUserId", "jellyfinDeviceId" FROM "user" WHERE "id" = 1 LIMIT 1"#,
                &[],
            )
            .await?
            .into_iter()
            .next();
        let settings = &self.job.settings;
        match self.server_type {
            PLEX => {
                if let Some(token) = admin
                    .as_ref()
                    .and_then(|a| text(a, "plexToken"))
                    .filter(|t| !t.is_empty())
                {
                    let scheme = if truthy(settings.get("/plex/useSsl")) {
                        "https"
                    } else {
                        "http"
                    };
                    self.plex = Some(Plex {
                        job: self.job.clone(),
                        http: self.job.state.outbound.clone(),
                        base: format!(
                            "{scheme}://{}:{}",
                            crate::media::js_string(settings.get("/plex/ip")),
                            crate::media::js_string(settings.get("/plex/port"))
                        ),
                        token,
                        client_id: settings.str("/clientId").to_owned(),
                    });
                } else {
                    tracing::error!("Plex admin is not configured.");
                }
                Ok(true)
            }
            JELLYFIN | EMBY => {
                let Some(admin) = admin else {
                    tracing::error!("Jellyfin admin is not configured.");
                    return Ok(false);
                };
                self.connect_jellyfin(&admin).await
            }
            _ => {
                tracing::error!("An admin is not configured.");
                Ok(false)
            }
        }
    }

    async fn connect_jellyfin(&mut self, admin: &Map<String, Value>) -> Result<bool> {
        let settings = &self.job.settings;
        let device = text(admin, "jellyfinDeviceId").filter(|d| !d.is_empty());
        let device = device.unwrap_or_else(|| String::from("Qk9UX3NlZXJy"));
        let version = if self.server_type == EMBY {
            String::from("1.0.0")
        } else {
            self.job.state.version.version.clone()
        };
        let token = settings.str("/jellyfin/apiKey");
        let token_part = if token.is_empty() {
            String::new()
        } else {
            format!(r#", Token="{token}""#)
        };
        let auth = format!(
            r#"MediaBrowser Client="Foreseerr", Device="Foreseerr", DeviceId="{device}", Version="{version}"{token_part}"#
        );
        let base = hostname(settings);
        let info = crate::outbound::send(
            self.job
                .state
                .outbound
                .get(format!("{base}/System/Info"))
                .header(reqwest::header::AUTHORIZATION, &auth)
                .header(reqwest::header::ACCEPT, "application/json")
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .timeout(LIBRARY_TIMEOUT),
        )
        .await;
        let failure = match info {
            Ok(r) if r.status().is_success() => None,
            Ok(r) => Some(r.status().as_u16()),
            Err(_) => Some(502),
        };
        if let Some(status) = failure {
            tracing::error!(
                label = "AvailabilitySync",
                status,
                error = "apiError",
                "Sync interrupted."
            );
            return Ok(false);
        }
        let user = text(admin, "jellyfinUserId").unwrap_or_default();
        match JellyfinClient::new(self.job.state.outbound.clone(), base, &auth, user) {
            Ok(client) => {
                self.jellyfin = Some(client);
                Ok(true)
            }
            Err(why) => Err(anyhow!("the Jellyfin client can't be built: {why}")),
        }
    }

    const fn server_name(&self) -> &'static str {
        match self.server_type {
            PLEX => "plex",
            JELLYFIN => "jellyfin",
            _ => "emby",
        }
    }

    const fn uses_plex(&self) -> bool {
        self.server_type == PLEX
    }

    const fn uses_jellyfin(&self) -> bool {
        self.server_type == JELLYFIN || self.server_type == EMBY
    }

    async fn check_movie(&mut self, mut media: MediaRow, mut detach: Vec<i64>) {
        let radarr = self.exists_in_radarr(&media, false).await;
        let radarr4k = self.exists_in_radarr(&media, true).await;
        let (exists, exists4k) = if self.uses_plex() {
            let mut plex = false;
            let mut plex4k = false;
            if Self::has_available_tier(&media, false) {
                plex = self.exists_in_plex(&mut media, false, &mut detach).await.0;
            }
            if Self::has_available_tier(&media, true) {
                plex4k = self.exists_in_plex(&mut media, true, &mut detach).await.0;
            }
            (plex || radarr, plex4k || radarr4k)
        } else if self.uses_jellyfin() {
            let jf = self.exists_in_jellyfin(&media, false).await.exists;
            let jf4k = self.exists_in_jellyfin(&media, true).await.exists;
            (jf || radarr, jf4k || radarr4k)
        } else {
            (false, false)
        };
        if !exists && media.status == AVAILABLE {
            media = self.media_updater(media, false, &mut detach).await;
        }
        if !exists4k && media.status4k == AVAILABLE {
            self.media_updater(media, true, &mut detach).await;
        }
    }

    async fn check_show(&mut self, mut media: MediaRow, mut detach: Vec<i64>) {
        // Only a Plex sync looks at the rating keys, and only for a
        // quality with something available.
        let mut plex = (false, Some(Vec::new()));
        let mut plex4k = (false, Some(Vec::new()));
        if self.uses_plex() {
            if Self::has_available_tier(&media, false) {
                plex = self.exists_in_plex(&mut media, false, &mut detach).await;
            }
            if Self::has_available_tier(&media, true) {
                plex4k = self.exists_in_plex(&mut media, true, &mut detach).await;
            }
        }
        let ((plex, plex_seasons), (plex4k, plex_seasons4k)) = (plex, plex4k);
        let jf = self.exists_in_jellyfin(&media, false).await;
        let jf4k = self.exists_in_jellyfin(&media, true).await;
        let (sonarr, sonarr_seasons) = self.exists_in_sonarr(&media, false).await;
        let (sonarr4k, sonarr_seasons4k) = self.exists_in_sonarr(&media, true).await;
        let (exists, exists4k) = if self.uses_plex() {
            (plex || sonarr, plex4k || sonarr4k)
        } else if self.uses_jellyfin() {
            (jf.exists || sonarr, jf4k.exists || sonarr4k)
        } else {
            (false, false)
        };
        let filtered = |four_k: bool| -> Vec<(i64, bool)> {
            let mut out: Vec<(i64, bool)> = Vec::new();
            for s in media
                .seasons
                .iter()
                .filter(|s| available_or_partial(season_status(s, four_k)))
            {
                merge(&mut out, &[(s.season_number, false)]);
            }
            out
        };
        let (server_seasons, server_seasons4k) = if self.uses_plex() {
            (plex_seasons, plex_seasons4k)
        } else {
            (jf.seasons, jf4k.seasons)
        };
        // A media server or Sonarr lookup that failed leaves the seasons
        // unknown, so that quality's seasons keep their availability.
        let unknown = server_seasons.is_none() || sonarr_seasons.is_none();
        let unknown4k = server_seasons4k.is_none() || sonarr_seasons4k.is_none();
        let mut finals = filtered(false);
        let mut finals4k = filtered(true);
        merge(&mut finals, server_seasons.as_deref().unwrap_or_default());
        merge(
            &mut finals4k,
            server_seasons4k.as_deref().unwrap_or_default(),
        );
        merge(&mut finals, sonarr_seasons.as_deref().unwrap_or_default());
        merge(
            &mut finals4k,
            sonarr_seasons4k.as_deref().unwrap_or_default(),
        );
        let mut partial = Vec::new();
        let mut partial4k = Vec::new();
        if let Some(show) = self.tmdb_show(&media).await {
            partial = self.partly_there(&media, &show, &jf.short, false);
            partial4k = self.partly_there(&media, &show, &jf4k.short, true);
            for season in media.seasons.iter().filter(|s| s.season_number != 0) {
                let has_episodes = show
                    .get("seasons")
                    .and_then(Value::as_array)
                    .and_then(|list| {
                        list.iter().find(|t| {
                            t.get("season_number").and_then(Value::as_i64)
                                == Some(season.season_number)
                        })
                    })
                    .is_some_and(|t| truthy(t.get("episode_count")));
                if has_episodes {
                    if !finals.iter().any(|(n, _)| *n == season.season_number) {
                        finals.push((season.season_number, false));
                    }
                    if !finals4k.iter().any(|(n, _)| *n == season.season_number) {
                        finals4k.push((season.season_number, false));
                    }
                }
            }
        }
        for four_k in [false, true] {
            let exists = if four_k { exists4k } else { exists };
            let any_season = |status: i64| {
                media
                    .seasons
                    .iter()
                    .any(|s| season_status(s, four_k) == status)
            };
            if !exists
                && (available_or_partial(media_status(&media, four_k))
                    || any_season(AVAILABLE)
                    || any_season(PARTIAL))
            {
                media = self.media_updater(media, four_k, &mut detach).await;
            }
        }
        if !unknown && (finals.iter().any(|(_, e)| !e) || !partial.is_empty()) {
            media = self
                .season_updater(media, &finals, &partial, false, &mut detach)
                .await;
        }
        if !unknown4k && (finals4k.iter().any(|(_, e)| !e) || !partial4k.is_empty()) {
            self.season_updater(media, &finals4k, &partial4k, true, &mut detach)
                .await;
        }
    }

    /// The available seasons that a scan would find only partly there: of
    /// `short` (see [`named::Found`]), those with fewer episodes than `show`
    /// lists that the default Sonarr doesn't have all of either.
    fn partly_there(
        &self,
        media: &MediaRow,
        show: &Value,
        short: &[(i64, i64)],
        four_k: bool,
    ) -> Vec<i64> {
        let totals = super::scantmdb::seasons_of(show, true);
        media
            .seasons
            .iter()
            .filter(|s| season_status(s, four_k) == AVAILABLE)
            .map(|s| s.season_number)
            .filter(|number| {
                let has = short.iter().find(|(n, _)| n == number);
                let total = totals.iter().find(|(n, _)| n == number);
                has.zip(total)
                    .is_some_and(|((_, has), (_, total))| has < total)
                    && !self.whole_season_in_sonarr(media, *number, four_k)
            })
            .collect()
    }

    /// Whether the Sonarr scan would call the season available.
    fn whole_season_in_sonarr(&self, media: &MediaRow, number: i64, four_k: bool) -> bool {
        let external = if four_k {
            media.external_service_id4k
        } else {
            media.external_service_id
        };
        self.sonarr
            .iter()
            .filter(|s| s.get("is4k") == Some(&Value::Bool(four_k)))
            .filter_map(|server| self.sonarr_season(server, external, number))
            .any(|season| {
                let count = |key: &str| season.pointer(key).and_then(Value::as_i64);
                let files = count("/statistics/episodeFileCount");
                files > Some(0) && files == count("/statistics/totalEpisodeCount")
            })
    }

    /// `getTvShowForScan` / `getShowByTvdbIdForScan`, `None` on failure.
    async fn tmdb_show(&self, media: &MediaRow) -> Option<Value> {
        let tmdb = &self.job.state.tmdb;
        let locale = match self.job.settings.str("/main/locale") {
            "" => "en",
            other => other,
        };
        let details = |id: i64| async move {
            tmdb.raw(
                &format!("/tv/{id}"),
                &[
                    ("language", locale.to_owned()),
                    ("append_to_response", String::from("keywords,external_ids")),
                ],
                900,
            )
            .await
        };
        let result = if media.tmdb_id != 0 {
            details(media.tmdb_id).await
        } else {
            let tvdb_id = media.tvdb_id.filter(|t| *t != 0)?;
            let found = tmdb
                .raw(
                    &format!("/find/{tvdb_id}"),
                    &[
                        ("external_source", String::from("tvdb_id")),
                        ("language", locale.to_owned()),
                    ],
                    900,
                )
                .await;
            match found.map(|f| f.pointer("/tv_results/0/id").and_then(Value::as_i64)) {
                Ok(Some(id)) => details(id).await,
                Ok(None) => Err(anyhow!("No show returned from API for ID {tvdb_id}")),
                Err(e) => Err(e),
            }
        };
        match result {
            Ok(show) => Some(Arc::unwrap_or_clone(show)),
            Err(e) => {
                tracing::debug!(
                    label = "AvailabilitySync",
                    error_message = %format!("{e:#}"),
                    "Failed to fetch TMDB data for show [TMDB ID {}]. Skipping season enrichment.",
                    media.tmdb_id
                );
                None
            }
        }
    }

    /// `mediaUpdater`: the quality marked deleted, its service data cleared
    /// unless an approved request is still in flight.
    async fn media_updater(
        &self,
        media: MediaRow,
        four_k: bool,
        detach: &mut Vec<i64>,
    ) -> MediaRow {
        let processing = self
            .job
            .state
            .db
            .scalar(
                &format!(
                    r#"SELECT COUNT(*) FROM "media_request" r WHERE r."mediaId" = ?1 AND {} AND r."status" = ?2"#,
                    Slot::quality(four_k).sql("r")
                ),
                &[Bind::Int(media.id), Bind::Int(APPROVED)],
            )
            .await;
        let processing = match processing {
            Ok(n) => n > 0,
            Err(e) => {
                log_failure(&media, four_k, &e);
                return media;
            }
        };
        let mut edit = MediaEdit::new(media);
        let m = &mut edit.after;
        if four_k {
            m.status4k = DELETED;
        } else {
            m.status = DELETED;
        }
        if !processing {
            if four_k {
                m.service_id4k = None;
                m.external_service_id4k = None;
                m.external_service_slug4k = None;
            } else {
                m.service_id = None;
                m.external_service_id = None;
                m.external_service_slug = None;
            }
            match (self.uses_plex(), self.uses_jellyfin(), four_k) {
                (true, _, true) => m.rating_key4k = None,
                (true, _, false) => m.rating_key = None,
                (false, true, true) => m.jellyfin_media_id4k = None,
                (false, true, false) => m.jellyfin_media_id = None,
                (false, false, _) => {}
            }
        }
        let movie = edit.after.media_type == "movie";
        tracing::debug!(
            label = "AvailabilitySync",
            "The {} {} [TMDB ID {}] was not found in any {} and {} instance. Status will be changed to deleted.",
            if four_k { "4K" } else { "non-4K" },
            if movie { "movie" } else { "show" },
            edit.after.tmdb_id,
            if movie { "Radarr" } else { "Sonarr" },
            self.server_name()
        );
        self.save(edit, four_k, detach).await
    }

    /// The save; the first one of a title also detaches the seasons its
    /// `find` left out.
    async fn save(&self, mut edit: MediaEdit, four_k: bool, detach: &mut Vec<i64>) -> MediaRow {
        let orphans = std::mem::take(detach);
        if let Err(e) = mediasave::save_with_orphans(&self.lc, &mut edit, &orphans).await {
            log_failure(&edit.after, four_k, &e);
        }
        edit.after
    }

    /// `seasonUpdater`; `partial` are available seasons that are only partly
    /// there.
    async fn season_updater(
        &self,
        media: MediaRow,
        seasons: &[(i64, bool)],
        partial: &[i64],
        four_k: bool,
        detach: &mut Vec<i64>,
    ) -> MediaRow {
        let pending: Vec<i64> = seasons
            .iter()
            .filter(|(_, e)| !e)
            .map(|(n, _)| *n)
            .collect();
        let non_special: Vec<i64> = pending.iter().copied().filter(|n| *n != 0).collect();
        let mut edit = MediaEdit::new(media);
        for season in &mut edit.after.seasons {
            if pending.contains(&season.season_number)
                && available_or_partial(season_status(season, four_k))
            {
                if four_k {
                    season.status4k = DELETED;
                } else {
                    season.status = DELETED;
                }
            } else if partial.contains(&season.season_number) {
                if four_k {
                    season.status4k = PARTIAL;
                } else {
                    season.status = PARTIAL;
                }
            }
        }
        if !partial.is_empty() {
            if media_status(&edit.after, four_k) == AVAILABLE && partial.iter().any(|n| *n != 0) {
                if four_k {
                    edit.after.status4k = PARTIAL;
                } else {
                    edit.after.status = PARTIAL;
                }
            }
            tracing::debug!(
                label = "AvailabilitySync",
                "Marking season(s) [{}] of the {} show [TMDB ID {}] as PARTIALLY_AVAILABLE because some episodes exist only as a named server's version.",
                partial.iter().map(i64::to_string).collect::<Vec<_>>().join(","),
                if four_k { "4K" } else { "non-4K" },
                edit.after.tmdb_id,
            );
        }
        if !non_special.is_empty() && media_status(&edit.after, four_k) == AVAILABLE {
            if four_k {
                edit.after.status4k = PARTIAL;
            } else {
                edit.after.status = PARTIAL;
            }
            tracing::debug!(
                label = "AvailabilitySync",
                "Marking the {} show [TMDB ID {}] as PARTIALLY_AVAILABLE because season(s) [{}] was not found in any Sonarr and {} instance.",
                if four_k { "4K" } else { "non-4K" },
                edit.after.tmdb_id,
                non_special.iter().map(i64::to_string).collect::<Vec<_>>().join(","),
                self.server_name()
            );
        }
        edit.after.last_season_change = Some(super::syncutil::iso(super::syncutil::now_ms()));
        self.save(edit, four_k, detach).await
    }

    /// `mediaExistsInRadarr`.
    async fn exists_in_radarr(&self, media: &MediaRow, four_k: bool) -> bool {
        let same_server_both = self.radarr.iter().any(|a| {
            self.radarr.iter().any(|b| {
                truthy(a.get("is4k")) != truthy(b.get("is4k"))
                    && a.get("hostname") == b.get("hostname")
                    && a.get("port") == b.get("port")
            })
        });
        let timeout = crate::servarr::api_timeout(&self.job.settings);
        let external = if four_k {
            media.external_service_id4k
        } else {
            media.external_service_id
        };
        let mut exists = false;
        for server in self
            .radarr
            .iter()
            .filter(|s| s.get("is4k") == Some(&Value::Bool(four_k)))
        {
            let Some(id) = external.filter(|id| *id != 0) else {
                continue;
            };
            match self
                .job
                .state
                .servarr
                .call(
                    server,
                    Method::GET,
                    &format!("/movie/{id}"),
                    &[],
                    None,
                    timeout,
                )
                .await
            {
                Ok(movie) => {
                    if movie.is_null()
                        || movie.get("tmdbId").and_then(Value::as_i64) != Some(media.tmdb_id)
                    {
                        continue;
                    }
                    if truthy(movie.get("hasFile")) {
                        let resolution = movie
                            .pointer("/movieFile/mediaInfo/resolution")
                            .and_then(Value::as_str)
                            .map(|r| r.split('x').map(str::to_owned).collect::<Vec<_>>());
                        let pair = resolution.filter(|r| r.len() == 2);
                        exists = match (&pair, same_server_both) {
                            (Some(r), true) => {
                                let wide = r
                                    .first()
                                    .map(|w| crate::jobs::syncutil::js_number_text(w))
                                    .and_then(|w| w.parse::<f64>().ok())
                                    .is_some_and(|w| w >= 2000.0);
                                if four_k {
                                    wide
                                } else {
                                    !wide
                                }
                            }
                            _ => true,
                        };
                    }
                }
                Err(e) => {
                    if http_status(&e) != Some(404) {
                        exists = true;
                        tracing::debug!(
                            label = "AvailabilitySync",
                            error_message = %format!("[Radarr] Failed to retrieve movie: {}", super::syncutil::axios_message(&e)),
                            "Failure retrieving the {} movie [TMDB ID {}] from Radarr.",
                            if four_k { "4K" } else { "non-4K" },
                            media.tmdb_id
                        );
                    }
                }
            }
            if exists {
                break;
            }
        }
        exists
    }

    /// `mediaExistsInSonarr`: whether the show exists and which of its
    /// seasons do, `None` when they couldn't be checked.
    async fn exists_in_sonarr(
        &mut self,
        media: &MediaRow,
        four_k: bool,
    ) -> (bool, Option<Vec<(i64, bool)>>) {
        let timeout = crate::servarr::api_timeout(&self.job.settings);
        let external = if four_k {
            media.external_service_id4k
        } else {
            media.external_service_id
        };
        let mut exists = false;
        let mut prevent = false;
        let servers: Vec<Value> = self
            .sonarr
            .iter()
            .filter(|s| s.get("is4k") == Some(&Value::Bool(four_k)))
            .cloned()
            .collect();
        for server in &servers {
            let Some(id) = external.filter(|id| *id != 0) else {
                continue;
            };
            match self
                .job
                .state
                .servarr
                .call(
                    server,
                    Method::GET,
                    &format!("/series/{id}"),
                    &[],
                    None,
                    timeout,
                )
                .await
            {
                Ok(series) if series.is_null() => {}
                Ok(series) => {
                    if media.tvdb_id.is_some()
                        && series.get("tvdbId").and_then(Value::as_i64) != media.tvdb_id
                    {
                        continue;
                    }
                    let key = format!("{}-{id}", crate::media::js_string(server.get("id")));
                    let seasons = if crate::episodeorder::other_order(&series).is_some() {
                        match self.aired_seasons(server, id, &series).await {
                            Ok(seasons) => Value::Array(seasons),
                            Err(e) => {
                                // Sonarr's own seasons are other episodes:
                                // leave this quality's seasons as they are.
                                exists = true;
                                prevent = true;
                                tracing::debug!(
                                    label = "AvailabilitySync",
                                    error_message = %format!("{e:#}"),
                                    "Failure counting the {} show [TMDB ID {}] by aired season in Sonarr.",
                                    if four_k { "4K" } else { "non-4K" },
                                    media.tmdb_id
                                );
                                continue;
                            }
                        }
                    } else {
                        series.get("seasons").cloned().unwrap_or(Value::Null)
                    };
                    self.sonarr_seasons.insert(key, seasons);
                    if let Some(Value::Object(stats)) = series.pointer("/statistics") {
                        if stats
                            .get("episodeFileCount")
                            .and_then(Value::as_f64)
                            .is_some_and(|n| n > 0.0)
                        {
                            exists = true;
                        }
                    } else {
                        exists = true;
                        prevent = true;
                    }
                }
                Err(e) => {
                    if http_status(&e) != Some(404) {
                        exists = true;
                        prevent = true;
                        tracing::debug!(
                            label = "AvailabilitySync",
                            error_message = %format!("[Sonarr] Failed to retrieve series by ID: {}", super::syncutil::axios_message(&e)),
                            "Failure retrieving the {} show [TMDB ID {}] from Sonarr.",
                            if four_k { "4K" } else { "non-4K" },
                            media.tmdb_id
                        );
                    }
                }
            }
        }
        if prevent {
            return (exists, None);
        }
        let mut seasons = Vec::new();
        for season in media
            .seasons
            .iter()
            .filter(|s| available_or_partial(season_status(s, four_k)))
        {
            if self.season_in_sonarr(&servers, external, season.season_number) {
                merge(&mut seasons, &[(season.season_number, true)]);
            }
        }
        (exists, Some(seasons))
    }

    /// The seasons of a series Sonarr numbers in another order than the
    /// aired one, counted per aired season (see
    /// `crate::episodeorder::aired_seasons`).
    async fn aired_seasons(&self, server: &Value, id: i64, series: &Value) -> Result<Vec<Value>> {
        let timeout = crate::servarr::api_timeout(&self.job.settings);
        let episodes = self
            .job
            .state
            .servarr
            .call(
                server,
                Method::GET,
                "/episode",
                &[("seriesId", id.to_string())],
                None,
                timeout,
            )
            .await
            .context("[Sonarr] Failed to retrieve episodes")?;
        let tvdb_id = series
            .get("tvdbId")
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow!("the Sonarr series has no TVDB id"))?;
        let catalog = crate::episodeorder::aired_catalog(&self.job.state.outbound, tvdb_id)
            .await
            .context("[TVDB] Failed to load the aired episode order")?;
        // Counted from no episodes, every season would look gone.
        let Some(episodes) = episodes.as_array().filter(|list| !list.is_empty()) else {
            return Err(anyhow!("[Sonarr] Sonarr listed no episodes for the series"));
        };
        Ok(crate::episodeorder::aired_seasons(&catalog, episodes))
    }

    fn season_in_sonarr(&self, servers: &[Value], external: Option<i64>, number: i64) -> bool {
        servers
            .iter()
            .filter_map(|server| self.sonarr_season(server, external, number))
            .any(|season| {
                season
                    .pointer("/statistics/episodeFileCount")
                    .and_then(Value::as_f64)
                    .is_some_and(|n| n > 0.0)
            })
    }

    /// The season as this Sonarr answered it for the title.
    fn sonarr_season(&self, server: &Value, external: Option<i64>, number: i64) -> Option<&Value> {
        let id = external.filter(|id| *id != 0)?;
        let key = format!("{}-{id}", crate::media::js_string(server.get("id")));
        self.sonarr_seasons
            .get(&key)?
            .as_array()?
            .iter()
            .find(|s| s.get("seasonNumber").and_then(Value::as_i64) == Some(number))
    }

    /// `mediaHasAvailableTier`: whether the quality has anything available
    /// to check (a movie's status; a show's status or any season's).
    fn has_available_tier(media: &MediaRow, four_k: bool) -> bool {
        if media.media_type == "movie" {
            return media_status(media, four_k) == AVAILABLE;
        }
        available_or_partial(media_status(media, four_k))
            || media
                .seasons
                .iter()
                .any(|s| available_or_partial(season_status(s, four_k)))
    }

    /// `getChildrenMetadata(key) ?? []`.
    async fn plex_children(&self, key: &str) -> Result<Vec<Value>, CallError> {
        match &self.plex {
            Some(plex) => Ok(plex.children(key).await?.unwrap_or_default()),
            None => Ok(Vec::new()),
        }
    }

    /// `probePlexRatingKey`: whether Plex still has this rating key, once
    /// per run. Only a 404 says it's gone; an empty answer or any other
    /// failure leaves it unverified.
    async fn probe_plex_key(&mut self, media: &MediaRow, key: &str) -> Probe {
        if let Some(known) = self.plex_probes.get(key) {
            return *known;
        }
        let probe = match self.probe_plex_key_uncached(media, key).await {
            Ok(probe) => probe,
            Err(e) if e.not_found => {
                self.plex_seasons.insert(key.to_owned(), Vec::new());
                Probe::Missing
            }
            Err(e) => {
                tracing::debug!(
                    label = "AvailabilitySync",
                    error_message = %e.message,
                    "Failure retrieving Plex metadata for rating key {key} [TMDB ID {}].",
                    media.tmdb_id
                );
                Probe::Error
            }
        };
        self.plex_probes.insert(key.to_owned(), probe);
        probe
    }

    async fn probe_plex_key_uncached(
        &mut self,
        media: &MediaRow,
        key: &str,
    ) -> Result<Probe, CallError> {
        let Some(plex) = &self.plex else {
            return Ok(Probe::Error);
        };
        let Some(item) = plex.metadata(key).await? else {
            return Ok(Probe::Error);
        };
        self.plex_metadata.insert(key.to_owned(), item);
        if media.media_type == "tv" {
            // Plex just confirmed the title, so a failed or unusable season
            // listing (even a 404) leaves it unverified, never missing.
            match plex.children(key).await {
                Ok(Some(children)) => {
                    self.plex_seasons.insert(key.to_owned(), children);
                }
                Ok(None) => return Ok(Probe::Error),
                Err(e) => {
                    tracing::debug!(
                        label = "AvailabilitySync",
                        error_message = %e.message,
                        "Failure listing the Plex seasons of rating key {key} [TMDB ID {}].",
                        media.tmdb_id
                    );
                    return Ok(Probe::Error);
                }
            }
        }
        Ok(Probe::Exists)
    }

    /// `dropStoredPlexRatingKey`: forget a key Plex no longer has, and save.
    async fn drop_plex_key(&self, media: &mut MediaRow, key: &str, detach: &mut Vec<i64>) {
        let keys = media.plex_rating_keys();
        if !keys.iter().any(|k| k == key) {
            return;
        }
        let mut edit = MediaEdit::new(media.clone());
        edit.after.plex_rating_keys = Some(keys.into_iter().filter(|k| k != key).collect());
        *media = self.save(edit, false, detach).await;
    }

    /// `seasonHasTieredEpisodes`: whether these episode versions (widths)
    /// count for the quality.
    fn season_has_tier(&self, widths: &[f64], four_k: bool) -> bool {
        if four_k {
            widths.iter().any(|w| *w >= 2000.0)
        } else if self.enable_4k_show {
            widths.iter().any(|w| *w < 2000.0)
        } else {
            !widths.is_empty()
        }
    }

    /// The episodes of a Plex season, remembered for both qualities: the
    /// quality's (exists, verified). Episodes without any version leave
    /// the season unverified: Plex hasn't analysed them yet.
    fn remember_episodes(
        &mut self,
        season_key: &str,
        episodes: &[Value],
        four_k: bool,
    ) -> (bool, bool) {
        let verified = episodes.iter().all(|e| !widths(e).is_empty());
        let versions: Vec<f64> = episodes.iter().flat_map(widths).collect();
        let exists = self.season_has_tier(&versions, four_k);
        self.plex_episode_exists
            .insert(episode_cache_key(season_key, four_k), (exists, verified));
        let other = self.season_has_tier(&versions, !four_k);
        self.plex_episode_exists
            .entry(episode_cache_key(season_key, !four_k))
            .or_insert((other, verified));
        (exists, verified)
    }

    /// `tvKeyHasTieredEpisodes`: whether any season under this show key has
    /// an episode of the quality, and whether every season looked at
    /// could be verified.
    async fn plex_key_has_tier(&mut self, key: &str, four_k: bool) -> (bool, bool) {
        let seasons = self.plex_seasons.get(key).cloned().unwrap_or_default();
        if seasons.is_empty() {
            return (false, false);
        }
        let mut verified = true;
        for season in &seasons {
            let season_key = plex_key(season.get("ratingKey"));
            if let Some((exists, known)) = self
                .plex_episode_exists
                .get(&episode_cache_key(&season_key, four_k))
                .copied()
            {
                verified &= known;
                if exists {
                    return (true, verified);
                }
                continue;
            }
            match self.plex_children(&season_key).await {
                Ok(episodes) => {
                    let (exists, known) = self.remember_episodes(&season_key, &episodes, four_k);
                    verified &= known;
                    if exists {
                        return (true, verified);
                    }
                }
                Err(_) => verified = false,
            }
        }
        (false, verified)
    }

    /// `mediaExistsInPlex`: every rating key stored for the title is
    /// checked, so a show split across a standard and a 4K library is found
    /// in either. The seasons are `None` when a key couldn't be checked.
    async fn exists_in_plex(
        &mut self,
        media: &mut MediaRow,
        four_k: bool,
        detach: &mut Vec<i64>,
    ) -> (bool, Option<Vec<(i64, bool)>>) {
        let tv = media.media_type == "tv";
        let mut exists = false;
        let mut failed = false;
        for key in media.plex_rating_keys() {
            match self.probe_plex_key(media, &key).await {
                Probe::Missing => {
                    self.drop_plex_key(media, &key, detach).await;
                    continue;
                }
                Probe::Error => {
                    exists = true;
                    failed = true;
                    continue;
                }
                Probe::Exists => {}
            }
            if exists {
                continue;
            }
            if !tv {
                let w = self.plex_metadata.get(&key).map(widths).unwrap_or_default();
                exists = if four_k {
                    w.is_empty() || w.iter().any(|x| *x >= 2000.0)
                } else {
                    !self.enable_4k_movie || w.is_empty() || w.iter().any(|x| *x < 2000.0)
                };
                continue;
            }
            if !four_k && !self.enable_4k_show {
                exists = true;
                continue;
            }
            let (has_tier, verified) = self.plex_key_has_tier(&key, four_k).await;
            exists = has_tier || !verified;
        }
        // A key that couldn't be checked counts every season as found:
        // that quality's seasons keep their availability.
        if failed {
            return (exists, None);
        }
        let mut seasons = Vec::new();
        if tv {
            let numbers: Vec<i64> = media
                .seasons
                .iter()
                .filter(|s| available_or_partial(season_status(s, four_k)))
                .map(|s| s.season_number)
                .collect();
            for number in numbers {
                if self.season_in_plex(media, number, four_k, detach).await {
                    merge(&mut seasons, &[(number, true)]);
                }
            }
        }
        (exists, Some(seasons))
    }

    /// `seasonExistsInPlex`: whether any of the title's keys has the season
    /// with an episode of the quality.
    async fn season_in_plex(
        &mut self,
        media: &mut MediaRow,
        number: i64,
        four_k: bool,
        detach: &mut Vec<i64>,
    ) -> bool {
        let mut saw_error = false;
        for key in media.plex_rating_keys() {
            if !self.plex_seasons.contains_key(&key) {
                match self.probe_plex_key(media, &key).await {
                    Probe::Missing => {
                        self.drop_plex_key(media, &key, detach).await;
                        continue;
                    }
                    Probe::Error => {
                        saw_error = true;
                        continue;
                    }
                    Probe::Exists => {}
                }
            }
            let Some(meta) = self.plex_seasons.get(&key).and_then(|list| {
                list.iter()
                    .find(|s| s.get("index").and_then(Value::as_i64) == Some(number))
            }) else {
                continue;
            };
            let season_key = plex_key(meta.get("ratingKey"));
            let cache_key = episode_cache_key(&season_key, four_k);
            if let Some((exists, verified)) = self.plex_episode_exists.get(&cache_key) {
                if *exists || !verified {
                    return true;
                }
                continue;
            }
            // Season metadata can outlive its files: Plex keeps empty
            // season entries, so the episodes decide.
            let Ok(episodes) = self.plex_children(&season_key).await else {
                // Assume it exists rather than remove it by mistake.
                self.plex_episode_exists.insert(cache_key, (true, true));
                return true;
            };
            let (exists, verified) = self.remember_episodes(&season_key, &episodes, four_k);
            if exists || !verified {
                return true;
            }
        }
        saw_error
    }

    /// `mediaExistsInJellyfin`.
    async fn exists_in_jellyfin(&mut self, media: &MediaRow, four_k: bool) -> InJellyfin {
        if self.named.concerns(media) {
            let job = self.job.clone();
            let found = job.unless_cancelled(self.beside_named(media, four_k)).await;
            return match found.unwrap_or_else(|| Err(String::from("Job aborted"))) {
                Ok(found) => InJellyfin {
                    exists: found.exists,
                    seasons: Some(found.seasons),
                    short: found.short,
                },
                Err(e) => {
                    log_jellyfin_failure(media, four_k, &e);
                    InJellyfin::new(true, None)
                }
            };
        }
        let (exists, prevent) = match self.jellyfin_lookup(media, four_k).await {
            Ok(found) => (found, false),
            Err(e) => {
                log_jellyfin_failure(media, four_k, &e);
                (true, true)
            }
        };
        if prevent {
            return InJellyfin::new(exists, None);
        }
        let mut seasons = Vec::new();
        if media.media_type == "tv" {
            for season in media
                .seasons
                .iter()
                .filter(|s| available_or_partial(season_status(s, four_k)))
            {
                if self
                    .season_in_jellyfin(media, season.season_number, four_k)
                    .await
                {
                    merge(&mut seasons, &[(season.season_number, true)]);
                }
            }
        }
        InJellyfin::new(exists, Some(seasons))
    }

    /// The lookup while a server of the title's kind is named; an error
    /// when an answer is missing.
    async fn beside_named(
        &mut self,
        media: &MediaRow,
        four_k: bool,
    ) -> Result<named::Found, String> {
        let key = if four_k {
            &media.jellyfin_media_id4k
        } else {
            &media.jellyfin_media_id
        };
        let Some(key) = key.as_deref().filter(|k| !k.is_empty()) else {
            return Ok(named::Found::default());
        };
        let Some(client) = &self.jellyfin else {
            return Ok(named::Found::default());
        };
        self.named.beside(client, media, four_k, key).await
    }

    async fn jellyfin_lookup(&mut self, media: &MediaRow, four_k: bool) -> Result<bool, String> {
        let Some(client) = &self.jellyfin else {
            return Ok(false);
        };
        let key = if four_k {
            &media.jellyfin_media_id4k
        } else {
            &media.jellyfin_media_id
        };
        let Some(key) = key.as_ref().filter(|k| !k.is_empty()) else {
            return Ok(false);
        };
        let item = match client.item_data(key).await {
            Ok(item) => item,
            Err(JfError::Failed { message, .. }) => return Err(message),
            Err(JfError::Unsure(why)) => return Err(why),
        };
        if media.media_type == "tv" && item.is_some() {
            let seasons = client.seasons(key).await.map_err(|e| match e {
                JfError::Failed { message, .. } => message,
                JfError::Unsure(why) => why,
            })?;
            self.jellyfin_seasons.insert(key.clone(), seasons);
        }
        Ok(item.is_some())
    }

    /// `seasonExistsInJellyfin`.
    async fn season_in_jellyfin(&mut self, media: &MediaRow, number: i64, four_k: bool) -> bool {
        let key = if four_k {
            &media.jellyfin_media_id4k
        } else {
            &media.jellyfin_media_id
        };
        let Some(series) = key.as_ref().filter(|k| !k.is_empty()) else {
            return false;
        };
        let Some(meta) = self
            .jellyfin_seasons
            .get(series)
            .and_then(|list| list.iter().find(|s| s.int("IndexNumber") == Some(number)))
        else {
            return false;
        };
        let cache_key = format!("{series}-{}", meta.id());
        if let Some(known) = self.jellyfin_episode_exists.get(&cache_key) {
            return *known;
        }
        let season_id = meta.id().to_owned();
        let exists = match &self.jellyfin {
            Some(client) => client
                .episodes(series, &season_id)
                .await
                .map_or(true, |episodes| !episodes.is_empty()),
            None => true,
        };
        self.jellyfin_episode_exists.insert(cache_key, exists);
        exists
    }
}

fn log_jellyfin_failure(media: &MediaRow, four_k: bool, e: &str) {
    tracing::debug!(
        label = "AvailabilitySync",
        error_message = %e,
        "Failure retrieving the {} {} [TMDB ID {}] from Jellyfin.",
        if four_k { "4K" } else { "non-4K" },
        if media.media_type == "tv" { "show" } else { "movie" },
        media.tmdb_id
    );
}

fn log_failure(media: &MediaRow, four_k: bool, e: &anyhow::Error) {
    tracing::debug!(
        label = "AvailabilitySync",
        error_message = %format!("{e:#}"),
        "Failure updating the {} {} [TMDB ID {}].",
        if four_k { "4K" } else { "non-4K" },
        if media.media_type == "tv" { "show" } else { "movie" },
        media.tmdb_id
    );
}

/// `new Map([...a, ...b])`: later values win, first positions stay.
fn merge(into: &mut Vec<(i64, bool)>, from: &[(i64, bool)]) {
    for (number, exists) in from {
        if let Some(slot) = into.iter_mut().find(|(n, _)| n == number) {
            slot.1 = *exists;
        } else {
            into.push((*number, *exists));
        }
    }
}

#[cfg(test)]
mod versiontests;

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_merge_like_spread() {
        let mut finals = vec![(1, false), (2, false)];
        merge(&mut finals, &[(2, true), (3, true)]);
        assert_eq!(
            finals,
            vec![(1, false), (2, true), (3, true)],
            "later wins, order kept"
        );
    }

    #[test]
    fn plex_widths() {
        let item = json!({"Media": [{"width": 3840}, {}]});
        assert_eq!(widths(&item), vec![3840.0, 0.0], "missing width is 0");
        assert!(widths(&json!({})).is_empty(), "no versions");
    }

    use crate::dbtx::scratch::{self, ints, Scratch};

    /// A run over a scratch database, with settings.json beside it.
    pub(in crate::jobs) struct Harness {
        pub(in crate::jobs) scratch: Scratch,
        pub(in crate::jobs) job: JobCtx,
        dir: std::path::PathBuf,
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            if let Err(e) = std::fs::remove_dir_all(&self.dir) {
                tracing::warn!("removing {} failed: {e}", self.dir.display());
            }
        }
    }

    pub(in crate::jobs) async fn harness(
        tag: &str,
        settings: Value,
        seed: &[&str],
    ) -> Result<Harness> {
        let scratch = scratch::sqlite(tag).await?;
        scratch::run(&scratch.db, seed).await?;
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-availability-{tag}-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), settings.to_string())?;
        let state = crate::state::AppState::for_tests(scratch.db.clone(), &dir)?;
        let settings = crate::settings::Settings::from_file_value(settings, None)?;
        let job = JobCtx::new(Arc::new(state), Arc::new(settings));
        Ok(Harness { scratch, job, dir })
    }

    /// Answer each request with the first route whose text is in its
    /// target, 404 otherwise; the port.
    ///
    /// # Errors
    ///
    /// When no port can be had.
    pub async fn serve(routes: Vec<(&'static str, u16, &'static str)>) -> Result<u16> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut buf = [0_u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(n) if n > 0 => request.extend_from_slice(buf.get(..n).unwrap_or(&[])),
                        _ => break,
                    }
                }
                let request = String::from_utf8_lossy(&request);
                let target = request.split(' ').nth(1).unwrap_or_default();
                let (status, body) = routes
                    .iter()
                    .find(|(needle, _, _)| target.contains(needle))
                    .map_or((404, "{}"), |(_, status, body)| (*status, *body));
                if status == 0 {
                    // Kept open until the caller gives up.
                    tokio::spawn(async move { socket.read(&mut buf).await });
                    continue;
                }
                let answer = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                if socket.write_all(answer.as_bytes()).await.is_err() {
                    continue;
                }
                if let Err(e) = socket.shutdown().await {
                    tracing::trace!("{e}");
                }
            }
        });
        Ok(port)
    }

    pub(in crate::jobs) const ADMIN: &str = r#"INSERT INTO "user" ("id", "email", "avatar", "permissions", "plexToken", "jellyfinUserId", "jellyfinDeviceId") VALUES (1, 'owner@example.test', '', 2, 'token', 'admin', 'device')"#;

    /// Show 1 (standard and 4K) fails to be looked up; show 2, the
    /// control, is gone from Plex and Jellyfin and has no Sonarr link.
    const SHOWS: [&str; 5] = [
        ADMIN,
        r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "tvdbId", "status", "status4k", "ratingKey", "ratingKey4k", "jellyfinMediaId", "jellyfinMediaId4k", "externalServiceId", "externalServiceId4k", "lastSeasonChange") VALUES (1, 'tv', 1399, 121361, 5, 5, 'rk-fail', 'rk-fail', 'jf-fail', 'jf-fail', 10, 10, '2020-01-01 00:00:00')"#,
        r#"INSERT INTO "season" ("seasonNumber", "status", "status4k", "mediaId") VALUES (1, 5, 5, 1), (2, 5, 5, 1)"#,
        r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "ratingKey", "jellyfinMediaId") VALUES (2, 'tv', 1400, 5, 'rk-gone', 'jf-gone')"#,
        r#"INSERT INTO "season" ("seasonNumber", "status", "mediaId") VALUES (1, 5, 2), (2, 5, 2)"#,
    ];

    fn tmdb_shows() {
        for id in [1399, 1400] {
            crate::tmdb::remember_for_tests(
                &format!("/tv/{id}"),
                &[
                    ("language", "en"),
                    ("append_to_response", "keywords,external_ids"),
                ],
                json!({
                    "id": id,
                    "seasons": [
                        { "season_number": 1, "episode_count": 10 },
                        { "season_number": 2, "episode_count": 10 },
                    ],
                }),
            );
        }
    }

    fn sonarr(port: u16, id: i64, is4k: bool) -> Value {
        json!({
            "id": id, "name": "Sonarr", "hostname": "127.0.0.1", "port": port,
            "apiKey": "key", "useSsl": false, "baseUrl": "", "is4k": is4k,
        })
    }

    async fn sync_shows(tag: &str, settings: Value) -> Result<()> {
        tmdb_shows();
        let h = harness(tag, settings, &SHOWS).await?;
        run(&h.job).await?;
        let db = &h.scratch.db;
        let failed = r#"SELECT "status" FROM "season" WHERE "mediaId" = 1 ORDER BY "seasonNumber""#;
        let failed4k =
            r#"SELECT "status4k" FROM "season" WHERE "mediaId" = 1 ORDER BY "seasonNumber""#;
        assert_eq!(
            ints(db, failed).await?,
            [AVAILABLE, AVAILABLE],
            "{tag}: kept"
        );
        assert_eq!(
            ints(db, failed4k).await?,
            [AVAILABLE, AVAILABLE],
            "{tag}: 4K kept"
        );
        let show = r#"SELECT "status", "status4k" FROM "media" WHERE "id" = 1 AND "lastSeasonChange" = '2020-01-01 00:00:00'"#;
        let row = db.rows(show, &[]).await?;
        assert_eq!(
            row.first().map(|r| (int(r, "status"), int(r, "status4k"))),
            Some((Some(AVAILABLE), Some(AVAILABLE))),
            "{tag}: the show is untouched"
        );
        let gone = r#"SELECT "status" FROM "season" WHERE "mediaId" = 2 ORDER BY "seasonNumber""#;
        assert_eq!(
            ints(db, gone).await?,
            [DELETED, DELETED],
            "{tag}: control removed"
        );
        let gone = r#"SELECT "status" FROM "media" WHERE "id" = 2"#;
        assert_eq!(
            ints(db, gone).await?,
            [DELETED],
            "{tag}: control show removed"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_plex_lookup_keeps_the_seasons() -> Result<()> {
        let port = serve(vec![("/library/metadata/rk-fail", 503, "{}")]).await?;
        let settings = json!({
            "main": { "mediaServerType": PLEX },
            "plex": { "ip": "127.0.0.1", "port": port, "useSsl": false },
            "sonarr": [], "radarr": [],
        });
        sync_shows("plex-503", settings).await
    }

    #[tokio::test]
    async fn a_failed_sonarr_lookup_keeps_the_seasons() -> Result<()> {
        let port = serve(vec![("/api/v3/series/10", 503, "{}")]).await?;
        let settings = json!({
            "main": { "mediaServerType": PLEX },
            "plex": { "ip": "127.0.0.1", "port": port, "useSsl": false },
            "sonarr": [sonarr(port, 0, false), sonarr(port, 1, true)], "radarr": [],
        });
        sync_shows("sonarr-503", settings).await
    }

    #[tokio::test]
    async fn a_failed_jellyfin_lookup_keeps_the_seasons() -> Result<()> {
        for (tag, status) in [("jellyfin-503", 503), ("jellyfin-500", 500)] {
            let port = serve(vec![
                ("/System/Info", 200, r#"{"Id":"server"}"#),
                ("ids=jf-fail", status, "{}"),
                ("ids=jf-gone", 200, r#"{"Items":[]}"#),
            ])
            .await?;
            let settings = json!({
                "main": { "mediaServerType": JELLYFIN },
                "jellyfin": { "ip": "127.0.0.1", "port": port, "useSsl": false, "urlBase": "", "apiKey": "key" },
                "sonarr": [], "radarr": [],
            });
            sync_shows(tag, settings).await?;
        }
        Ok(())
    }

    /// Plex accepts the connection and never answers: a cancel ends the
    /// run, and nothing is taken for gone.
    #[tokio::test]
    async fn a_cancel_ends_a_sync_waiting_for_plex() -> Result<()> {
        tmdb_shows();
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let h = harness(
            "plex-silent",
            plex_only(silent.local_addr()?.port()),
            &SHOWS,
        )
        .await?;
        let job = h.job.clone();
        let cancel = async {
            let connection = silent.accept().await;
            job.cancel();
            connection
        };
        let both = async { tokio::join!(run(&h.job), cancel) };
        let (ran, connection) =
            tokio::time::timeout(std::time::Duration::from_secs(20), both).await?;
        ran?;
        connection?;
        let status = r#"SELECT "status" FROM "media" ORDER BY "id""#;
        assert_eq!(
            ints(&h.scratch.db, status).await?,
            [AVAILABLE, AVAILABLE],
            "both shows kept"
        );
        Ok(())
    }

    #[tokio::test]
    async fn pages_past_titles_the_sync_removed() -> Result<()> {
        let port = serve(Vec::new()).await?;
        let settings = json!({
            "main": { "mediaServerType": PLEX },
            "plex": { "ip": "127.0.0.1", "port": port, "useSsl": false },
            "sonarr": [], "radarr": [],
        });
        // More than a page of movies that are no longer anywhere.
        let movies = format!(
            r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES {}"#,
            (1..=120)
                .map(|id| format!("({id}, 'movie', {}, 5)", 1000 + id))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let h = harness("paging", settings, &[ADMIN, &movies]).await?;
        sync(&h.job).await?;
        let left = r#"SELECT COUNT(*) FROM "media" WHERE "status" <> 7"#;
        assert_eq!(ints(&h.scratch.db, left).await?, [0], "every title checked");
        Ok(())
    }

    /// A TMDB show with seasons 1 to `seasons`, ten episodes each.
    fn tmdb_show(id: i64, seasons: i64) {
        crate::tmdb::remember_for_tests(
            &format!("/tv/{id}"),
            &[
                ("language", "en"),
                ("append_to_response", "keywords,external_ids"),
            ],
            json!({
                "id": id,
                "seasons": (1..=seasons)
                    .map(|n| json!({ "season_number": n, "episode_count": 10 }))
                    .collect::<Vec<_>>(),
            }),
        );
    }

    fn plex_only(port: u16) -> Value {
        json!({
            "main": { "mediaServerType": PLEX },
            "plex": { "ip": "127.0.0.1", "port": port, "useSsl": false },
            "sonarr": [], "radarr": [],
        })
    }

    async fn plex_keys(db: &Db, id: i64) -> Result<Value> {
        let sql = format!(r#"SELECT "plexRatingKeys" FROM "media" WHERE "id" = {id}"#);
        Ok(db
            .rows(&sql, &[])
            .await?
            .first()
            .and_then(|r| r.get("plexRatingKeys").cloned())
            .unwrap_or(Value::Null))
    }

    /// Season 1 is in the 1080p library, seasons 2 to 4 in the 4K one,
    /// which scanned last and took `ratingKey`: both keys are checked.
    #[tokio::test]
    async fn a_show_split_across_libraries_stays_available() -> Result<()> {
        const EPISODES_1080: &str = r#"{"MediaContainer":{"Metadata":[{"Media":[{"width":1920}]},{"Media":[{"width":1920}]}]}}"#;
        const EPISODES_4K: &str = r#"{"MediaContainer":{"Metadata":[{"Media":[{"width":3840}]},{"Media":[{"width":3840}]}]}}"#;
        let port = serve(vec![
            (
                "/library/metadata/split-1080/children",
                200,
                r#"{"MediaContainer":{"Metadata":[{"index":1,"ratingKey":"season-a"}]}}"#,
            ),
            (
                "/library/metadata/split-4k/children",
                200,
                r#"{"MediaContainer":{"Metadata":[{"index":2,"ratingKey":"season-b"},{"index":3,"ratingKey":"season-c"},{"index":4,"ratingKey":"season-d"}]}}"#,
            ),
            ("/library/metadata/season-a/children", 200, EPISODES_1080),
            ("/library/metadata/season-b/children", 200, EPISODES_4K),
            ("/library/metadata/season-c/children", 200, EPISODES_4K),
            ("/library/metadata/season-d/children", 200, EPISODES_4K),
            (
                "/library/metadata/split-1080",
                200,
                r#"{"MediaContainer":{"Metadata":[{"ratingKey":"split-1080"}]}}"#,
            ),
            (
                "/library/metadata/split-4k",
                200,
                r#"{"MediaContainer":{"Metadata":[{"ratingKey":"split-4k"}]}}"#,
            ),
        ])
        .await?;
        tmdb_show(2010, 4);
        let h = harness(
            "plex-split",
            plex_only(port),
            &[
                ADMIN,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "ratingKey", "ratingKey4k", "plexRatingKeys") VALUES (1, 'tv', 2010, 5, 'split-4k', 'split-4k', '["split-1080","split-4k"]')"#,
                r#"INSERT INTO "season" ("seasonNumber", "status", "status4k", "mediaId") VALUES (1, 5, 1, 1), (2, 5, 1, 1), (3, 5, 1, 1), (4, 5, 1, 1)"#,
            ],
        )
        .await?;
        sync(&h.job).await?;
        let db = &h.scratch.db;
        let seasons =
            r#"SELECT "status" FROM "season" WHERE "mediaId" = 1 ORDER BY "seasonNumber""#;
        assert_eq!(
            ints(db, seasons).await?,
            [AVAILABLE; 4],
            "every season is still available"
        );
        let show = r#"SELECT "status" FROM "media" WHERE "id" = 1"#;
        assert_eq!(ints(db, show).await?, [AVAILABLE], "the show too");
        assert_eq!(
            plex_keys(db, 1).await?,
            json!(r#"["split-1080","split-4k"]"#),
            "both keys kept"
        );
        Ok(())
    }

    /// A stored key Plex answers 404 for is forgotten; when it was the last
    /// one, the title is gone.
    #[tokio::test]
    async fn a_missing_plex_key_is_dropped() -> Result<()> {
        let port = serve(vec![
            (
                "/library/metadata/live-season/children",
                200,
                r#"{"MediaContainer":{"Metadata":[{"Media":[{"width":1920}]}]}}"#,
            ),
            (
                "/library/metadata/live/children",
                200,
                r#"{"MediaContainer":{"Metadata":[{"index":1,"ratingKey":"live-season"}]}}"#,
            ),
            (
                "/library/metadata/live",
                200,
                r#"{"MediaContainer":{"Metadata":[{"ratingKey":"live"}]}}"#,
            ),
        ])
        .await?;
        tmdb_show(2012, 1);
        tmdb_show(2014, 1);
        let h = harness(
            "plex-dropped",
            plex_only(port),
            &[
                ADMIN,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "ratingKey", "ratingKey4k", "plexRatingKeys") VALUES (1, 'tv', 2012, 5, 'dead', 'dead', '["dead","live"]')"#,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "ratingKey") VALUES (2, 'tv', 2014, 5, 'only-dead')"#,
                r#"INSERT INTO "season" ("seasonNumber", "status", "mediaId") VALUES (1, 5, 1), (1, 5, 2)"#,
            ],
        )
        .await?;
        sync(&h.job).await?;
        let db = &h.scratch.db;
        assert_eq!(
            plex_keys(db, 1).await?,
            json!(r#"["live"]"#),
            "dead key dropped"
        );
        let rows = db
            .rows(
                r#"SELECT "status", "ratingKey", "ratingKey4k" FROM "media" WHERE "id" = 1"#,
                &[],
            )
            .await?;
        let row = rows.first().context("show 1")?;
        assert_eq!(int(row, "status"), Some(AVAILABLE), "still available");
        assert_eq!(
            (text(row, "ratingKey"), text(row, "ratingKey4k")),
            (Some(String::from("dead")), Some(String::from("dead"))),
            "the deep-link keys are left alone"
        );
        let season = r#"SELECT "status" FROM "season" WHERE "mediaId" = 1"#;
        assert_eq!(
            ints(db, season).await?,
            [AVAILABLE],
            "found under the live key"
        );

        // Its only key (from ratingKey, none stored yet) is gone too.
        assert_eq!(plex_keys(db, 2).await?, json!("[]"), "nothing left");
        let rows = db
            .rows(
                r#"SELECT "status", "ratingKey" FROM "media" WHERE "id" = 2"#,
                &[],
            )
            .await?;
        let row = rows.first().context("show 2")?;
        assert_eq!(int(row, "status"), Some(DELETED), "removed");
        assert_eq!(text(row, "ratingKey"), None, "deep link cleared");
        let season = r#"SELECT "status" FROM "season" WHERE "mediaId" = 2"#;
        assert_eq!(ints(db, season).await?, [DELETED], "its season too");
        Ok(())
    }

    #[tokio::test]
    async fn an_approved_service_request_doesnt_keep_the_service_ids() -> Result<()> {
        let port = serve(Vec::new()).await?;
        let settings = json!({
            "main": { "mediaServerType": PLEX },
            "plex": { "ip": "127.0.0.1", "port": port, "useSsl": false },
            "sonarr": [], "radarr": [],
        });
        // Two movies gone everywhere, each with an approved request: the
        // first for the default copy, the second on labelled server 1.
        let h = harness(
            "service-request",
            settings,
            &[
                ADMIN,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "ratingKey", "serviceId") VALUES (1, 'movie', 1, 5, 'rk-1', 0), (2, 'movie', 2, 5, 'rk-2', 0)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "isServiceRequest", "serverId") VALUES (1, 2, 'movie', 1, 1, false, 0), (2, 2, 'movie', 2, 1, true, 1)"#,
            ],
        )
        .await?;
        for id in [1, 2] {
            crate::tmdb::remember_title_for_tests(
                "movie",
                id,
                "en",
                json!({"title": "Movie", "release_date": "2020-01-01"}),
            );
        }
        sync(&h.job).await?;
        let db = &h.scratch.db;
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media" ORDER BY "id""#).await?,
            [DELETED, DELETED],
            "both are gone"
        );
        assert_eq!(
            ints(
                db,
                r#"SELECT "id" FROM "media" WHERE "serviceId" IS NOT NULL"#
            )
            .await?,
            [1],
            "only the one whose own copy is still on its way keeps its server"
        );
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media_request" WHERE "id" = 2"#).await?,
            [APPROVED],
            "the service request goes on"
        );
        Ok(())
    }
}
