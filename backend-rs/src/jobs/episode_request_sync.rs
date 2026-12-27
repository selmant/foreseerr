//! `episode-request-sync`: `server/job/episodeRequestSync.ts` with the
//! parts of `server/lib/watchAhead.ts` and `Tvdb.getEpisodeCatalog` it
//! uses.
//!
//! Approved episode-selection requests are reconciled with Sonarr: ongoing
//! (`after`) requests pick up new episodes, watch-ahead requests extend
//! their window past what the requester has played in Jellyfin, episodes
//! with files complete, missing ones are monitored and searched, and a
//! request whose episodes are all done completes (through
//! `crate::lifecycle`, which runs the request hooks). Watch-ahead episodes
//! are monitored once; one that is unmonitored again before it has a file
//! was removed by someone else, so it is marked instead of fetched again.
//! One that was downloaded and then lost its file while Sonarr still
//! monitors it is unmonitored, once, so Sonarr doesn't download it again.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::{anyhow, Result};
use reqwest::Method;
use serde_json::{Map, Value};

use super::syncutil::{axios_message, date_ph, int, iso, now_ms, opt_date_bind, parse_js_date, Tx};
use super::JobCtx;
use crate::db::{Bind, Db, EpisodeRequestRow, RequestRow};
use crate::jellyfin::Item;
use crate::library::{Lib, Link};
use crate::lifecycle::{
    episode_code, episodes_done, log_out_of_order, Entity, EpisodesDone, Lc, APPROVED, COMPLETED,
    FAILED,
};
use crate::notify::Kind;
use crate::serviceslot::opted_in;
use crate::settings::public::truthy;

/// `DEFAULT_WATCH_AHEAD_EPISODE_COUNT` and its bounds.
const DEFAULT_WATCH_AHEAD: i64 = 10;
const MIN_WATCH_AHEAD: i64 = 1;
const MAX_WATCH_AHEAD: i64 = 50;

static RUNNING: AtomicBool = AtomicBool::new(false);

/// The episode children (by id) the last run that looked found missing from
/// the order their series uses in Sonarr. One episode list may be partial
/// (Sonarr refreshing the series), so a child is marked `FAILED` only when
/// two runs in a row miss it. Kept in memory: a restart only delays it.
static MISSED: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Mutex::default);

/// The downloaded children (by id) whose file the last run found gone while
/// Sonarr still monitored them. While Sonarr swaps a file for a better one
/// the episode briefly has none, so one is let go only when two runs in a
/// row find it without a file. Kept in memory, as [`MISSED`].
static LOST: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Mutex::default);

/// `episodeRequestSync.running`.
#[must_use]
pub fn running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// `TvdbEpisodeCatalogItem`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEpisode {
    /// `tvdbId`.
    pub tvdb_id: i64,
    /// `seasonNumber`.
    pub season: i64,
    /// `episodeNumber`.
    pub episode: i64,
    /// `title`.
    pub title: String,
    /// `airDate`.
    pub air_date: Option<String>,
}

/// `watchAheadEpisodeCount(value)` for a stored count.
#[must_use]
pub fn watch_ahead_count(value: Option<i64>) -> i64 {
    value.map_or(DEFAULT_WATCH_AHEAD, |n| {
        n.clamp(MIN_WATCH_AHEAD, MAX_WATCH_AHEAD)
    })
}

/// A Jellyfin episode as `playedTvdbIdsFromJellyfin` reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayedEpisode {
    /// `ProviderIds.Tvdb`.
    pub tvdb_id: Option<String>,
    /// `ParentIndexNumber`.
    pub season: Option<i64>,
    /// `IndexNumber`.
    pub episode: Option<i64>,
    /// `UserData.Played === true`.
    pub played: bool,
    /// `UserData.PlayCount > 0`: Jellyfin clears `Played` when an episode
    /// is started again, but only "mark unwatched" clears the count.
    pub started: bool,
}

impl PlayedEpisode {
    /// A Jellyfin episode item.
    #[must_use]
    pub fn from_item(item: &Item) -> Self {
        Self {
            tvdb_id: item.provider("Tvdb").map(str::to_owned),
            season: item.int("ParentIndexNumber"),
            episode: item.int("IndexNumber"),
            played: item.played(),
            started: item.user_num("PlayCount").is_some_and(|n| n > 0.0),
        }
    }
}

/// `playedTvdbIdsFromJellyfin(catalog, items)`.
#[must_use]
pub fn played_tvdb_ids(catalog: &[CatalogEpisode], items: &[PlayedEpisode]) -> HashSet<i64> {
    let known: HashSet<i64> = catalog.iter().map(|e| e.tvdb_id).collect();
    let mut by_number: HashMap<(i64, i64), i64> = HashMap::new();
    for e in catalog.iter().filter(|e| e.season > 0) {
        by_number.insert((e.season, e.episode), e.tvdb_id);
    }
    let mut played = HashSet::new();
    for item in items.iter().filter(|i| i.played) {
        let raw = item
            .tvdb_id
            .as_deref()
            .filter(|t| !t.is_empty())
            .and_then(|t| t.trim().parse::<i64>().ok());
        if let Some(id) = raw.filter(|id| known.contains(id)) {
            played.insert(id);
            continue;
        }
        if let (Some(s), Some(e)) = (item.season, item.episode) {
            if let Some(mapped) = by_number.get(&(s, e)) {
                played.insert(*mapped);
            }
        }
    }
    played
}

/// The episode a watch-ahead's window starts at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Start {
    /// The episode.
    pub tvdb_id: i64,
    /// Whether the viewer is past it: the window starts at the next one,
    /// which may not exist yet.
    pub watched: bool,
}

/// How far the viewer of a watch-ahead is, by TVDB id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// The episodes in Jellyfin the viewer has played.
    pub played: HashSet<i64>,
    /// The episodes in Jellyfin the viewer never started, or marked
    /// unwatched.
    pub unwatched: HashSet<i64>,
    /// Where the request's window started last ([`recorded_start`]).
    pub start: Option<Start>,
}

impl Progress {
    /// What Jellyfin lists of the series, with the recorded `start`.
    #[must_use]
    pub fn read(
        catalog: &[CatalogEpisode],
        mut items: Vec<PlayedEpisode>,
        start: Option<Start>,
    ) -> Self {
        let played = played_tvdb_ids(catalog, &items);
        for item in &mut items {
            item.played = !item.played && !item.started;
        }
        let mut unwatched = played_tvdb_ids(catalog, &items);
        unwatched.retain(|id| !played.contains(id));
        Self {
            played,
            unwatched,
            start,
        }
    }
}

/// Where the window of `user_id`'s watch-ahead request `row` started last.
///
/// An episode of `catalog`; `None` for another user's or another kind of
/// request. `episodeEndTvdbId` is the same episode once the viewer is past
/// it. TVDB sometimes replaces an announced episode's id: a start it no
/// longer has is found by its number.
#[must_use]
pub fn recorded_start(row: &RequestRow, user_id: i64, catalog: &[CatalogEpisode]) -> Option<Start> {
    if row.episode_selection_type.as_deref() != Some("watchAhead")
        || row.requested_by_id != Some(user_id)
    {
        return None;
    }
    let start = row.episode_start_tvdb_id?;
    let watched = row.episode_end_tvdb_id == Some(start);
    let mut regular = catalog.iter().filter(|e| e.season > 0);
    if regular.clone().any(|e| e.tvdb_id == start) {
        return Some(Start {
            tvdb_id: start,
            watched,
        });
    }
    let gone = row.episodes.iter().find(|e| e.tvdb_id == start)?;
    let number = (gone.season_number, gone.episode_number);
    regular
        .clone()
        .find(|e| (e.season, e.episode) >= number)
        .or_else(|| regular.next_back())
        .map(|e| Start {
            tvdb_id: e.tvdb_id,
            watched: match (e.season, e.episode).cmp(&number) {
                std::cmp::Ordering::Less => true,
                std::cmp::Ordering::Equal => watched,
                std::cmp::Ordering::Greater => false,
            },
        })
}

/// The episodes to keep ready: `count` from after the last played one.
///
/// Jellyfin forgets an episode when its file is deleted, so fewer played
/// episodes than before don't move the window back before its recorded
/// start. The unwatched episodes in Jellyfin right before it do: the viewer
/// marked them unwatched, to start over say. A deleted, played or restarted
/// episode ends that run, so seasons skipped earlier don't count.
#[must_use]
pub fn watch_ahead_window(
    catalog: &[CatalogEpisode],
    count: i64,
    progress: &Progress,
) -> Vec<CatalogEpisode> {
    let regular: Vec<&CatalogEpisode> = catalog.iter().filter(|e| e.season > 0).collect();
    let take = usize::try_from(watch_ahead_count(Some(count))).unwrap_or(0);
    let after_played = regular
        .iter()
        .rposition(|e| progress.played.contains(&e.tvdb_id))
        .map_or(0, |i| i + 1);
    let recorded = progress.start.map_or(0, |start| {
        regular
            .iter()
            .position(|e| e.tvdb_id == start.tvdb_id)
            .map_or(0, |i| i + usize::from(start.watched))
    });
    let reached = after_played.max(recorded);
    let marked_unwatched = regular
        .iter()
        .take(reached)
        .rev()
        .take_while(|e| progress.unwatched.contains(&e.tvdb_id))
        .count();
    regular
        .into_iter()
        .skip(reached - marked_unwatched)
        .take(take)
        .cloned()
        .collect()
}

/// The start to record for a window: its first episode, or the last one of
/// the series, as watched, when the window is empty.
#[must_use]
pub fn window_start<'a>(
    catalog: &'a [CatalogEpisode],
    desired: &'a [CatalogEpisode],
) -> Option<&'a CatalogEpisode> {
    desired
        .first()
        .or_else(|| catalog.iter().rfind(|e| e.season > 0))
}

/// `Tvdb.getEpisodeCatalog({ tvId })` in its default language, in TVDB's
/// `default` order as the request UI lists episodes (the window is counted
/// in the numbers the viewer requested by); matching Sonarr's numbers uses
/// the aired order instead ([`crate::episodeorder::aired_catalog`]).
async fn episode_catalog(job: &JobCtx, show_id: i64) -> Result<Vec<CatalogEpisode>> {
    let client = &job.state.outbound;
    crate::tvdb::ensure_instance(client).await?;
    let show = job
        .state
        .tmdb
        .tv(show_id, crate::tvdb::DEFAULT_LANGUAGE)
        .await?;
    let tvdb_id = show
        .pointer("/external_ids/tvdb_id")
        .and_then(Value::as_i64)
        .filter(|id| *id != 0 && *id != -1)
        .ok_or_else(|| anyhow!("[TVDB] TVDB ID not found for series"))?;
    crate::episodeorder::catalog_in(client, tvdb_id, crate::episodeorder::TVDB_DEFAULT).await
}

/// A Sonarr series and its episodes for one server.
#[derive(Clone)]
struct Context {
    server: Value,
    series: Value,
    episodes: Vec<Value>,
    prevent_search: bool,
}

/// `episodeRequestSync.run()`.
///
/// # Errors
///
/// Database errors listing the requests.
pub async fn run(job: &JobCtx) -> Result<()> {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let _running = super::Running::new(&RUNNING, job);
    sync(job).await
}

async fn sync(job: &JobCtx) -> Result<()> {
    let lc = Lc {
        state: Arc::clone(&job.state),
        settings: Arc::clone(&job.settings),
    };
    let ids = job
        .state
        .db
        .rows(
            r#"SELECT CAST("id" AS BIGINT) AS "id" FROM "media_request" WHERE "type" = 'tv' AND "status" = ?1 AND "episodeSelectionType" IS NOT NULL AND "isServiceRequest" = false ORDER BY "id" ASC"#,
            &[Bind::Int(APPROVED)],
        )
        .await?;
    let mut cache: HashMap<String, Context> = HashMap::new();
    for id in ids.iter().filter_map(|r| int(r, "id")) {
        if job.cancelled() {
            break;
        }
        let outcome = async {
            let Some(mut request) = lc.load(id).await? else {
                return Ok(());
            };
            let Some(context) = sonarr_context(job, &request, &mut cache).await? else {
                return Ok(());
            };
            reconcile(job, &lc, &mut request, &context).await
        }
        .await;
        if let Err(e) = outcome {
            tracing::warn!(
                label = "Episode Request Sync",
                request_id = id,
                error_message = %e,
                "Failed to synchronize episode request"
            );
        }
    }
    Ok(())
}

/// The Sonarr server a request is followed on: its own when that is of the
/// request's quality (as when it is sent), else the one that has its media,
/// else the default.
fn request_server(
    servers: &[Value],
    server_id: Option<i64>,
    service_id: Option<i64>,
    four_k: bool,
) -> Option<&Value> {
    let has_id =
        |s: &Value, id: Option<i64>| id.is_some() && s.get("id").and_then(Value::as_i64) == id;
    let same_quality = |s: &Value| s.get("is4k") == Some(&Value::Bool(four_k));
    servers
        .iter()
        .find(|s| has_id(s, server_id) && same_quality(s))
        .or_else(|| servers.iter().find(|s| has_id(s, service_id)))
        .or_else(|| {
            servers
                .iter()
                .find(|s| truthy(s.get("isDefault")) && same_quality(s))
        })
}

async fn sonarr_get(
    job: &JobCtx,
    server: &Value,
    path: &str,
    query: &[(&str, String)],
) -> Result<Value> {
    job.state
        .servarr
        .call(
            server,
            Method::GET,
            path,
            query,
            None,
            crate::servarr::api_timeout(&job.settings),
        )
        .await
}

/// `getSonarrContext`.
async fn sonarr_context(
    job: &JobCtx,
    request: &Entity,
    cache: &mut HashMap<String, Context>,
) -> Result<Option<Context>> {
    let Some(media) = &request.media else {
        return Err(anyhow!("serviceId is missing"));
    };
    let four_k = request.row.is4k;
    let service_id = if four_k {
        media.service_id4k
    } else {
        media.service_id
    };
    let external = if four_k {
        media.external_service_id4k
    } else {
        media.external_service_id
    };
    let mut servers = job
        .settings
        .get("/sonarr")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // A labelled server holds a copy this request isn't for.
    servers.retain(|s| !opted_in(s));
    let id_of = |s: &Value| s.get("id").and_then(Value::as_i64);
    let server = request_server(&servers, request.row.server_id, service_id, four_k);
    let Some(server) = server.cloned() else {
        return Ok(None);
    };
    let external_id = if service_id == id_of(&server) {
        external
    } else {
        let Some(tvdb_id) = media.tvdb_id.filter(|t| *t != 0) else {
            return Ok(None);
        };
        let all = sonarr_get(job, &server, "/series", &[])
            .await
            .map_err(|e| anyhow!("[Sonarr] Failed to retrieve series: {}", axios_message(&e)))?;
        let found = all
            .as_array()
            .and_then(|list| {
                list.iter()
                    .find(|s| s.get("tvdbId").and_then(Value::as_i64) == Some(tvdb_id))
            })
            .and_then(|s| s.get("id").and_then(Value::as_i64));
        let Some(found) = found else {
            return Ok(None);
        };
        Some(found)
    };
    let Some(external_id) = external_id.filter(|id| *id != 0) else {
        return Ok(None);
    };
    let key = format!(
        "{}:{external_id}",
        crate::media::js_string(server.get("id"))
    );
    if let Some(cached) = cache.get(&key) {
        return Ok(Some(cached.clone()));
    }
    let series = sonarr_get(job, &server, &format!("/series/{external_id}"), &[])
        .await
        .map_err(|e| {
            anyhow!(
                "[Sonarr] Failed to retrieve series by ID: {}",
                axios_message(&e)
            )
        })?;
    let answer = match sonarr_get(
        job,
        &server,
        "/episode",
        &[("seriesId", external_id.to_string())],
    )
    .await
    {
        Ok(answer) => answer,
        Err(e) => {
            tracing::error!(
                label = "Sonarr API",
                error_message = %axios_message(&e),
                series_id = external_id,
                "Failed to retrieve episodes"
            );
            return Err(anyhow!("Failed to get episodes"));
        }
    };
    let Some(episodes) = usable_episodes(answer)
        .map_err(|e| anyhow!("[Sonarr] Series {external_id}: {e}; skipping it this run"))?
    else {
        if expects_episodes(&series) {
            tracing::warn!(
                label = "Episode Request Sync",
                series_id = external_id,
                "Sonarr listed no episodes for a series it counts episodes for; skipping its requests this run"
            );
        } else {
            tracing::debug!(
                label = "Episode Request Sync",
                series_id = external_id,
                "Sonarr lists no episodes for the series yet; skipping its requests this run"
            );
        }
        return Ok(None);
    };
    warn_stalled_grabs(job, &server, external_id, &episodes).await;
    let context = Context {
        prevent_search: truthy(server.get("preventSearch")),
        server,
        series,
        episodes,
    };
    cache.insert(key, context.clone());
    Ok(Some(context))
}

/// Grabs already warned about, by server, episode and grab date: each is
/// logged once per run of the process, not on every sync.
static WARNED_GRABS: LazyLock<Mutex<HashSet<(String, i64, i64)>>> = LazyLock::new(Mutex::default);

/// Logs the episodes of a series Sonarr 5 grabbed hours ago that never
/// arrived and that its queue no longer has. The queue is read only when
/// an episode looks stuck; Sonarr 4 reports no grab date, so never there.
async fn warn_stalled_grabs(job: &JobCtx, server: &Value, series_id: i64, episodes: &[Value]) {
    let now = crate::clock::now_millis();
    let server_id = crate::media::js_string(server.get("id")).into_owned();
    let stuck: Vec<(&Value, i64)> = episodes
        .iter()
        .filter_map(|e| Some((e, crate::sonarrfiles::stalled_grab(e, false, now)?)))
        .filter(|(e, grabbed)| {
            episode_int(e, "id").is_some_and(|id| {
                !crate::sync::lock(&WARNED_GRABS).contains(&(server_id.clone(), id, *grabbed))
            })
        })
        .collect();
    if stuck.is_empty() {
        return;
    }
    let queued = match sonarr_get(
        job,
        server,
        "/queue/details",
        &[
            ("seriesId", series_id.to_string()),
            ("includeEpisode", String::from("true")),
        ],
    )
    .await
    {
        Ok(Value::Array(items)) => crate::sonarrfiles::queued_episode_ids(&items),
        Ok(_) | Err(_) => return,
    };
    for (episode, grabbed) in stuck {
        let Some(id) = episode_int(episode, "id").filter(|id| !queued.contains(id)) else {
            continue;
        };
        if !crate::sync::lock(&WARNED_GRABS).insert((server_id.clone(), id, grabbed)) {
            continue;
        }
        tracing::warn!(
            label = "Episode Request Sync",
            series_id,
            episode_id = id,
            grab_date = %sonarr_text(episode, "grabDate").unwrap_or_default(),
            "S{:02}E{:02} was grabbed in Sonarr over {} hours ago, but it never downloaded and Sonarr's queue no longer has it",
            episode_int(episode, "seasonNumber").unwrap_or_default(),
            episode_int(episode, "episodeNumber").unwrap_or_default(),
            crate::sonarrfiles::STALLED_GRAB_MS / 3_600_000
        );
    }
}

/// Sonarr's answer for a series' episodes as a list to act on: `None` when
/// it lists none, an error when it isn't a list. Read as the series'
/// episodes, either would leave every requested episode out (and mark it
/// `FAILED` on a series in another order), so the run skips the series.
fn usable_episodes(answer: Value) -> Result<Option<Vec<Value>>> {
    match answer {
        Value::Array(list) if list.is_empty() => Ok(None),
        Value::Array(list) => Ok(Some(list)),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Object(_) => {
            Err(anyhow!(
                "its episodes came back as something else than a list"
            ))
        }
    }
}

/// Whether Sonarr counts episodes for a series (`statistics`).
fn expects_episodes(series: &Value) -> bool {
    ["/statistics/totalEpisodeCount", "/statistics/episodeCount"]
        .iter()
        .any(|p| series.pointer(p).and_then(Value::as_i64).unwrap_or(0) > 0)
}

/// A new `EpisodeRequest` row.
struct NewEpisode {
    tvdb_id: i64,
    season: i64,
    episode: i64,
    title: Option<String>,
    air_date: Option<String>,
    status: i64,
}

/// `episodeRepository.save([...new EpisodeRequest(...)])`.
async fn insert_episodes(job: &JobCtx, request_id: i64, episodes: &[NewEpisode]) -> Result<()> {
    if episodes.is_empty() {
        return Ok(());
    }
    let mut tx = Tx::begin(&job.state.db).await?;
    insert_episodes_in(&mut tx, request_id, episodes).await?;
    tx.commit().await
}

/// [`insert_episodes`] as part of a transaction.
async fn insert_episodes_in(tx: &mut Tx, request_id: i64, episodes: &[NewEpisode]) -> Result<()> {
    for e in episodes {
        tx.insert_id(
            r#"INSERT INTO "episode_request" ("tvdbId", "seasonNumber", "episodeNumber", "title", "airDate", "status", "requestId") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING CAST("id" AS BIGINT) AS "id""#,
            &[
                Bind::Int(e.tvdb_id),
                Bind::Int(e.season),
                Bind::Int(e.episode),
                Bind::OptText(e.title.clone()),
                Bind::OptText(e.air_date.clone()),
                Bind::Int(e.status),
                Bind::Int(request_id),
            ],
        )
        .await?;
    }
    Ok(())
}

fn episode_int(e: &Value, key: &str) -> Option<i64> {
    e.get(key).and_then(Value::as_i64)
}

fn sonarr_text(e: &Value, key: &str) -> Option<String> {
    e.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// `awaitingMonitor`. Watch-ahead children are monitored once. After that
/// Sonarr's flag wins: an episode someone else unmonitored, or a completed
/// child whose file was deleted on purpose, stays unmonitored. Only
/// children in the current window are monitored: older ones are behind the
/// viewer and may have been cleaned up already.
const fn awaits_monitor(in_window: bool, has_file: bool, status: i64, monitored_at: bool) -> bool {
    in_window && !has_file && status != COMPLETED && !monitored_at
}

/// Whether a missing episode is a search candidate. A completed child lost
/// its file on purpose, so it is skipped even when Sonarr still monitors it.
const fn wants_search(is_new: bool, monitored: bool, awaiting: bool, status: i64) -> bool {
    (is_new || monitored || awaiting) && status != COMPLETED
}

/// Whether a window child was removed by someone else: Foreseerr already
/// monitored it (or it was downloaded) and it is now unmonitored without a
/// file. It is shown instead of fetched again.
const fn removed_externally(
    has_file: bool,
    monitored: bool,
    status: i64,
    monitored_at: bool,
) -> bool {
    !has_file && !monitored && (status == COMPLETED || monitored_at)
}

/// Whether Foreseerr takes back its monitor of a watch-ahead child: it
/// monitored the episode, the episode was downloaded, and the file is gone
/// while Sonarr still monitors it. A cleanup app that deletes the file
/// without unmonitoring the episode (Maintainerr's season delete, as
/// watch-ahead seasons are already unmonitored) leaves it to Sonarr's RSS
/// sync, which downloads it again. Done once: `monitoredAt` is cleared
/// with it, so an episode monitored again in Sonarr is left alone.
const fn takes_back_monitor(
    has_file: bool,
    monitored: bool,
    status: i64,
    monitored_at: bool,
) -> bool {
    !has_file && monitored && status == COMPLETED && monitored_at
}

/// Whether a child missing from the order its series uses in Sonarr (or
/// without its file) was missing the last time too, and so is acted on now;
/// remembered as missed once otherwise.
fn missed_again(missed: &mut HashSet<i64>, child: i64) -> bool {
    if missed.remove(&child) {
        true
    } else {
        missed.insert(child);
        false
    }
}

/// Whether a `FAILED` child back in Sonarr's order is monitored and
/// searched as a new one. A watch-ahead child follows the window rule as
/// any other: only inside the current window, as older ones are behind the
/// viewer.
const fn revival_wanted(watch_ahead: bool, in_window: bool) -> bool {
    !watch_ahead || in_window
}

/// Whether every episode of a non-empty watch-ahead window was removed.
fn window_inactive(window: &HashSet<i64>, removed: &HashSet<i64>) -> bool {
    !window.is_empty() && window.iter().all(|t| removed.contains(t))
}

/// Whether Sonarr says the series has ended.
fn has_ended(series: &Value) -> Result<bool> {
    match series.get("status") {
        Some(Value::String(s)) => Ok(s.to_lowercase() == "ended"),
        _ => Err(anyhow!("toLowerCase is missing")),
    }
}

/// `reconcileRequest`.
async fn reconcile(job: &JobCtx, lc: &Lc, request: &mut Entity, context: &Context) -> Result<()> {
    let mut by_tvdb: HashMap<i64, &Value> = HashMap::new();
    for e in &context.episodes {
        if let Some(t) = episode_int(e, "tvdbId") {
            by_tvdb.insert(t, e);
        }
    }
    let selection = request.row.episode_selection_type.clone();
    let mut additions: HashSet<i64> = HashSet::new();
    let mut inserted = false;
    let mut catalog_ready = true;
    let mut caught_up = false;
    let mut window: Option<HashSet<i64>> = None;
    let order = crate::episodeorder::other_order(&context.series);
    if selection.as_deref() == Some("after") {
        let start = request.row.episode_start_tvdb_id.unwrap_or(-1);
        let known: HashSet<i64> = request.row.episodes.iter().map(|e| e.tvdb_id).collect();
        let fresh = if order.is_some() {
            // Sonarr's numbers aren't the aired ones: compare and store in
            // the aired order, which the request was made in.
            let tvdb_id = context
                .series
                .get("tvdbId")
                .and_then(Value::as_i64)
                .ok_or_else(|| anyhow!("the Sonarr series has no TVDB id"))?;
            let catalog = crate::episodeorder::aired_catalog(&job.state.outbound, tvdb_id).await?;
            aired_after(&catalog, start, &by_tvdb, &known)?
        } else {
            sonarr_after(&context.episodes, start, &by_tvdb, &known)?
        };
        insert_episodes(job, request.row.id, &fresh).await?;
        inserted = !fresh.is_empty();
        additions.extend(fresh.iter().map(|e| e.tvdb_id));
    } else if selection.as_deref() == Some("watchAhead") {
        let Some(expansion) = expand_watch_ahead(job, request, &by_tvdb, &mut additions).await?
        else {
            return Ok(());
        };
        catalog_ready = expansion.ready;
        caught_up = expansion.caught_up;
        inserted = expansion.inserted;
        window = expansion.window;
    }
    if inserted {
        if let Some(fresh) = lc.load(request.row.id).await? {
            *request = fresh;
        }
    }
    let now = now_ms();
    let mut unmonitored: Vec<Value> = Vec::new();
    let mut newly_monitored: Vec<i64> = Vec::new();
    let mut deleted: Vec<(i64, Value, String)> = Vec::new();
    let mut searchable: Vec<(i64, Value)> = Vec::new();
    let mut removed_changed: Vec<(i64, Option<i64>)> = Vec::new();
    let mut removed: HashSet<i64> = HashSet::new();
    let db = &job.state.db;
    let mut left_out = Vec::new();
    let watch_ahead = selection.as_deref() == Some("watchAhead");
    for child in &mut request.row.episodes {
        let Some(episode) = by_tvdb.get(&child.tvdb_id) else {
            // Missing from aired order means Sonarr hasn't caught up yet;
            // another order may never have it.
            if order.is_some() && child.status == APPROVED {
                let again = missed_again(&mut crate::sync::lock(&MISSED), child.id);
                if again {
                    child.status = FAILED;
                    set_child_status(db, child.id, FAILED).await?;
                    left_out.push(episode_code(child));
                }
            }
            continue;
        };
        crate::sync::lock(&MISSED).remove(&child.id);
        let in_window = window.as_ref().is_some_and(|w| w.contains(&child.tvdb_id));
        let revived = child.status == FAILED;
        if revived {
            tracing::info!(
                label = "Episode Request Sync",
                request_id = request.row.id,
                "Episode S{:02}E{:02} [TVDB ID {}] is in the episode order the series uses in Sonarr again; requesting it",
                child.season_number,
                child.episode_number,
                child.tvdb_id
            );
            revive(child);
            save_revived(db, child.id).await?;
        }
        let is_new = additions.contains(&child.tvdb_id)
            || (revived && revival_wanted(watch_ahead, in_window));
        let has_file = truthy(episode.get("hasFile"));
        let monitored = truthy(episode.get("monitored"));
        let monitored_at = child.monitored_at.is_some();
        let awaiting = awaits_monitor(in_window, has_file, child.status, monitored_at);
        if (is_new || awaiting) && !monitored {
            unmonitored.push(episode.get("id").cloned().unwrap_or(Value::Null));
        }
        if awaiting {
            newly_monitored.push(child.id);
        }
        if takes_back_monitor(has_file, monitored, child.status, monitored_at) {
            let again = missed_again(&mut crate::sync::lock(&LOST), child.id);
            if again {
                deleted.push((
                    child.id,
                    episode.get("id").cloned().unwrap_or(Value::Null),
                    episode_code(child),
                ));
            }
        } else {
            crate::sync::lock(&LOST).remove(&child.id);
        }
        if let Some(window) = &window {
            let gone = window.contains(&child.tvdb_id)
                && removed_externally(has_file, monitored, child.status, monitored_at);
            if gone {
                removed.insert(child.tvdb_id);
            }
            if gone != child.unmonitored_at.is_some() {
                let at = gone.then_some(now);
                child.unmonitored_at = at.map(iso);
                removed_changed.push((child.id, at));
            }
        }
        if has_file {
            if child.status != COMPLETED {
                child.status = COMPLETED;
                set_child_status(db, child.id, COMPLETED).await?;
            }
            continue;
        }
        let aired = episode
            .get("airDateUtc")
            .filter(|v| truthy(Some(v)))
            .is_none_or(|v| {
                v.as_str()
                    .and_then(parse_js_date)
                    .is_some_and(|at| at <= now)
            });
        if wants_search(is_new, monitored, awaiting, child.status)
            && !context.prevent_search
            && child.search_triggered_at.is_none()
            && aired
        {
            searchable.push((child.id, episode.get("id").cloned().unwrap_or(Value::Null)));
        }
    }
    if let Some(order) = order {
        log_out_of_order(request.row.id, order, &left_out);
    }
    save_child_dates(db, "unmonitoredAt", &removed_changed).await?;
    if let Some(window) = &window {
        let inactive = window_inactive(window, &removed);
        if inactive != request.row.watch_ahead_inactive_at.is_some() {
            let at = inactive.then_some(now);
            save_inactive_at(db, request.row.id, at).await?;
            request.row.watch_ahead_inactive_at = at.map(iso);
        }
    }
    monitor_and_search(job, context, unmonitored, &newly_monitored, &searchable).await?;
    unmonitor_deleted(job, context, &request.row, &deleted).await?;
    let done = episodes_done(&request.row.episodes);
    let reads_status = match selection.as_deref() {
        Some("after") => true,
        Some("watchAhead") => catalog_ready && caught_up,
        _ => false,
    };
    let ended = reads_status && has_ended(&context.series)?;
    let may_complete = match selection.as_deref() {
        Some("after" | "watchAhead") => ended,
        _ => true,
    };
    if !may_complete {
        return Ok(());
    }
    match done {
        EpisodesDone::Complete => {
            if let Some(mut fresh) = lc.load(request.row.id).await? {
                fresh.row.status = COMPLETED;
                lc.save(&mut fresh).await?;
            }
        }
        EpisodesDone::AllFailed => {
            if let Some(mut fresh) = lc.load(request.row.id).await? {
                tracing::warn!(
                    label = "Episode Request Sync",
                    request_id = request.row.id,
                    "None of the requested episodes are in the {} episode order the series uses in Sonarr; marking the request FAILED",
                    order.unwrap_or(crate::episodeorder::OFFICIAL)
                );
                fresh.row.status = FAILED;
                lc.save(&mut fresh).await?;
                if let Some(media) = fresh.media.clone() {
                    lc.send_request_notification(&fresh, media, Kind::MediaFailed);
                }
            }
        }
        EpisodesDone::Pending => {}
    }
    Ok(())
}

/// `ongoing` additions in Sonarr's numbers, which are the aired ones: the
/// episodes from the request's start onward that it doesn't have yet.
fn sonarr_after(
    episodes: &[Value],
    start: i64,
    by_tvdb: &HashMap<i64, &Value>,
    known: &HashSet<i64>,
) -> Result<Vec<NewEpisode>> {
    let boundary = by_tvdb
        .get(&start)
        .ok_or_else(|| anyhow!("Sonarr does not contain the ongoing request boundary"))?;
    let (b_season, b_episode) = (
        episode_int(boundary, "seasonNumber").unwrap_or(0),
        episode_int(boundary, "episodeNumber").unwrap_or(0),
    );
    Ok(episodes
        .iter()
        .filter_map(|e| {
            let season = episode_int(e, "seasonNumber")?;
            let number = episode_int(e, "episodeNumber")?;
            let tvdb_id = episode_int(e, "tvdbId")?;
            let after =
                season > 0 && (season > b_season || (season == b_season && number >= b_episode));
            (after && !known.contains(&tvdb_id)).then(|| NewEpisode {
                tvdb_id,
                season,
                episode: number,
                title: sonarr_text(e, "title"),
                air_date: sonarr_text(e, "airDate"),
                status: if truthy(e.get("hasFile")) {
                    COMPLETED
                } else {
                    APPROVED
                },
            })
        })
        .collect())
}

/// `ongoing` additions on a series Sonarr numbers in another order: the
/// aired-order episodes from the start onward, numbered as aired, that
/// Sonarr's order has (matched by TVDB id) and the request doesn't.
fn aired_after(
    catalog: &[CatalogEpisode],
    start: i64,
    by_tvdb: &HashMap<i64, &Value>,
    known: &HashSet<i64>,
) -> Result<Vec<NewEpisode>> {
    Ok(crate::episodeorder::aired_from(catalog, start)?
        .into_iter()
        .filter(|e| !known.contains(&e.tvdb_id))
        .filter_map(|e| {
            let sonarr = by_tvdb.get(&e.tvdb_id)?;
            Some(NewEpisode {
                tvdb_id: e.tvdb_id,
                season: e.season,
                episode: e.episode,
                title: Some(e.title.clone()),
                air_date: e
                    .air_date
                    .clone()
                    .or_else(|| sonarr_text(sonarr, "airDate")),
                status: if truthy(sonarr.get("hasFile")) {
                    COMPLETED
                } else {
                    APPROVED
                },
            })
        })
        .collect())
}

/// A `FAILED` child back in the order its series uses in Sonarr, requested
/// afresh: `APPROVED`, its monitor, removal and search stamps cleared. They
/// date from before it failed; kept, a watch-ahead child would never be
/// monitored again, and one Sonarr doesn't monitor would count as removed.
fn revive(child: &mut EpisodeRequestRow) {
    child.status = APPROVED;
    child.monitored_at = None;
    child.unmonitored_at = None;
    child.search_triggered_at = None;
}

/// What [`revive`] changed, in one statement.
async fn save_revived(db: &Db, child: i64) -> Result<()> {
    db.execute(
        r#"UPDATE "episode_request" SET "status" = ?1, "monitoredAt" = NULL, "unmonitoredAt" = NULL, "searchTriggeredAt" = NULL, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2"#,
        &[Bind::Int(APPROVED), Bind::Int(child)],
    )
    .await?;
    Ok(())
}

/// An episode child's `status`.
async fn set_child_status(db: &Db, child: i64, status: i64) -> Result<()> {
    db.execute(
        r#"UPDATE "episode_request" SET "status" = ?1, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2"#,
        &[Bind::Int(status), Bind::Int(child)],
    )
    .await?;
    Ok(())
}

/// `monitorEpisodes` and the `monitoredAt` stamps, then `searchEpisodes`
/// and the `searchTriggeredAt` stamps.
async fn monitor_and_search(
    job: &JobCtx,
    context: &Context,
    unmonitored: Vec<Value>,
    newly_monitored: &[i64],
    searchable: &[(i64, Value)],
) -> Result<()> {
    let timeout = crate::servarr::api_timeout(&job.settings);
    let client = &job.state.servarr;
    if !unmonitored.is_empty() {
        let mut body = Map::new();
        body.insert(
            String::from("episodeIds"),
            Value::Array(unmonitored.clone()),
        );
        body.insert(String::from("monitored"), Value::Bool(true));
        if let Err(e) = client
            .call(
                &context.server,
                Method::PUT,
                "/episode/monitor",
                &[],
                Some(&Value::Object(body)),
                timeout,
            )
            .await
        {
            let ids = Value::Array(unmonitored);
            tracing::error!(
                label = "Sonarr API",
                error_message = %axios_message(&e),
                episode_ids = %ids,
                "Failed to monitor episodes"
            );
            return Err(anyhow!("Failed to monitor episodes"));
        }
    }
    let monitored_at = Some(now_ms());
    let monitored: Vec<(i64, Option<i64>)> =
        newly_monitored.iter().map(|c| (*c, monitored_at)).collect();
    save_child_dates(&job.state.db, "monitoredAt", &monitored).await?;
    if searchable.is_empty() {
        return Ok(());
    }
    let mut body = Map::new();
    body.insert(String::from("name"), Value::from("EpisodeSearch"));
    body.insert(
        String::from("episodeIds"),
        Value::Array(searchable.iter().map(|(_, id)| id.clone()).collect()),
    );
    client
        .call(
            &context.server,
            Method::POST,
            "/command",
            &[],
            Some(&Value::Object(body)),
            timeout,
        )
        .await
        .map_err(|e| anyhow!("[Sonarr] Failed to run command: {}", axios_message(&e)))?;
    let searched_at = Some(now_ms());
    let searched: Vec<(i64, Option<i64>)> =
        searchable.iter().map(|(c, _)| (*c, searched_at)).collect();
    save_child_dates(&job.state.db, "searchTriggeredAt", &searched).await
}

/// Whether another approved request is for the same copy of the series as
/// this one. Sonarr's monitor flag is shared: an episode this request is
/// done with may be one the other still waits for, so it is left alone.
async fn shared_series(db: &Db, row: &RequestRow) -> Result<bool> {
    let Some(media_id) = row.media_id else {
        return Ok(false);
    };
    let others = db
        .scalar(
            &format!(
                r#"SELECT COUNT(*) FROM "media_request" r WHERE r."mediaId" = ?1 AND {} AND r."status" = ?2 AND r."id" != ?3"#,
                row.slot().sql("r")
            ),
            &[
                Bind::Int(media_id),
                Bind::Int(APPROVED),
                Bind::Int(row.id),
            ],
        )
        .await?;
    Ok(others > 0)
}

/// Unmonitor the `deleted` children's episodes in Sonarr (child id, Sonarr
/// episode id, code; see [`takes_back_monitor`]) and clear their
/// `monitoredAt`, unless another request shares the series.
async fn unmonitor_deleted(
    job: &JobCtx,
    context: &Context,
    request: &RequestRow,
    deleted: &[(i64, Value, String)],
) -> Result<()> {
    if deleted.is_empty() {
        return Ok(());
    }
    if shared_series(&job.state.db, request).await? {
        tracing::debug!(
            label = "Episode Request Sync",
            request_id = request.id,
            "Another approved request is for the series; its deleted episodes stay monitored"
        );
        return Ok(());
    }
    let ids = Value::Array(deleted.iter().map(|(_, id, _)| id.clone()).collect());
    let mut body = Map::new();
    body.insert(String::from("episodeIds"), ids.clone());
    body.insert(String::from("monitored"), Value::Bool(false));
    if let Err(e) = job
        .state
        .servarr
        .call(
            &context.server,
            Method::PUT,
            "/episode/monitor",
            &[],
            Some(&Value::Object(body)),
            crate::servarr::api_timeout(&job.settings),
        )
        .await
    {
        tracing::error!(
            label = "Sonarr API",
            error_message = %axios_message(&e),
            episode_ids = %ids,
            "Failed to unmonitor episodes"
        );
        return Err(anyhow!("Failed to unmonitor episodes"));
    }
    let codes: Vec<String> = deleted.iter().map(|(_, _, code)| code.clone()).collect();
    let (files, they) = if codes.len() == 1 {
        ("its file", "it isn't")
    } else {
        ("their files", "they aren't")
    };
    tracing::info!(
        label = "Episode Request Sync",
        "{} of request {} lost {files} after being downloaded; unmonitored in Sonarr so {they} downloaded again",
        crate::lifecycle::listed(&codes),
        request.id
    );
    let cleared: Vec<(i64, Option<i64>)> = deleted.iter().map(|(c, _, _)| (*c, None)).collect();
    save_child_dates(&job.state.db, "monitoredAt", &cleared).await
}

/// Set a date column of episode children (`None` clears it), in one
/// transaction as `episodeRepository.save([...])` writes them.
async fn save_child_dates(db: &Db, column: &str, dates: &[(i64, Option<i64>)]) -> Result<()> {
    if dates.is_empty() {
        return Ok(());
    }
    let pg = db.is_postgres();
    let mut tx = Tx::begin(db).await?;
    for (child, at) in dates {
        tx.execute(
            &format!(
                r#"UPDATE "episode_request" SET "{column}" = {}, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2"#,
                date_ph(pg, 1)
            ),
            &[opt_date_bind(pg, *at), Bind::Int(*child)],
        )
        .await?;
    }
    tx.commit().await
}

/// `watchAheadInactiveAt` alone, outside `crate::lifecycle`: saving the
/// request would run its hooks and send it to Sonarr again.
async fn save_inactive_at(db: &Db, request_id: i64, at: Option<i64>) -> Result<()> {
    let pg = db.is_postgres();
    db.execute(
        &format!(
            r#"UPDATE "media_request" SET "watchAheadInactiveAt" = {}, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2"#,
            date_ph(pg, 1)
        ),
        &[opt_date_bind(pg, at), Bind::Int(request_id)],
    )
    .await?;
    Ok(())
}

/// Where a watch-ahead's window starts, with its new children: how far the
/// viewer got, which Jellyfin no longer knows once the watched files are
/// deleted. Not saved through `crate::lifecycle` either, and `updatedAt`
/// stays, so watching doesn't list the request as just modified.
///
/// `false`, with nothing written, when the request isn't as `request` was
/// read anymore: someone edited it while Sonarr, TVDB and Jellyfin were asked.
async fn save_window(
    db: &Db,
    request: &RequestRow,
    start: Start,
    fresh: &[NewEpisode],
) -> Result<bool> {
    let mut tx = Tx::begin(db).await?;
    let unedited = tx
        .execute(
            r#"UPDATE "media_request" SET "episodeStartTvdbId" = ?1, "episodeEndTvdbId" = ?2 WHERE "id" = ?3 AND "status" = ?4 AND "episodeSelectionType" = 'watchAhead' AND COALESCE("requestedById", 0) = ?5 AND COALESCE("episodeStartTvdbId", 0) = ?6 AND COALESCE("watchAheadCount", 0) = ?7"#,
            &[
                Bind::Int(start.tvdb_id),
                Bind::OptInt(start.watched.then_some(start.tvdb_id)),
                Bind::Int(request.id),
                Bind::Int(request.status),
                Bind::Int(request.requested_by_id.unwrap_or(0)),
                Bind::Int(request.episode_start_tvdb_id.unwrap_or(0)),
                Bind::Int(request.watch_ahead_count.unwrap_or(0)),
            ],
        )
        .await?;
    if unedited == 0 {
        return Ok(false);
    }
    insert_episodes_in(&mut tx, request.id, fresh).await?;
    tx.commit().await?;
    Ok(true)
}

/// What `expandWatchAhead` found.
#[derive(Default)]
struct Expansion {
    /// `ready`: the catalog and the play history were read.
    ready: bool,
    /// `caughtUp`: nothing is left to watch ahead.
    caught_up: bool,
    /// Whether children were added.
    inserted: bool,
    /// `window`: the tvdb ids of the desired window, once ready.
    window: Option<HashSet<i64>>,
}

/// `expandWatchAhead`; `None` when the request was edited meanwhile.
async fn expand_watch_ahead(
    job: &JobCtx,
    request: &Entity,
    by_tvdb: &HashMap<i64, &Value>,
    additions: &mut HashSet<i64>,
) -> Result<Option<Expansion>> {
    let Some(media) = request.media.as_ref().filter(|m| m.tmdb_id != 0) else {
        return Ok(Some(Expansion::default()));
    };
    let catalog = match episode_catalog(job, media.tmdb_id).await {
        Ok(catalog) => catalog,
        Err(e) => {
            tracing::warn!(
                label = "Episode Request Sync",
                request_id = request.row.id,
                tmdb_id = media.tmdb_id,
                error_message = %format!("{e:#}"),
                "Failed to load TVDB catalog for watch-ahead sync"
            );
            return Ok(Some(Expansion::default()));
        }
    };
    let series_id = if request.row.is4k {
        media.jellyfin_media_id4k.clone()
    } else {
        media.jellyfin_media_id.clone()
    };
    let user_id = request.row.requested_by_id.unwrap_or(0);
    let start = recorded_start(&request.row, user_id, &catalog);
    let Some(progress) =
        played_for_series(job, user_id, series_id.as_deref(), &catalog, start).await
    else {
        return Ok(Some(Expansion::default()));
    };
    slide_window(job, &request.row, by_tvdb, additions, &catalog, &progress).await
}

/// Move a watch-ahead's window to where its viewer is: its start is
/// recorded and the episodes it doesn't have yet become children. `None`
/// when the request was edited meanwhile.
async fn slide_window(
    job: &JobCtx,
    request: &RequestRow,
    by_tvdb: &HashMap<i64, &Value>,
    additions: &mut HashSet<i64>,
    catalog: &[CatalogEpisode],
    progress: &Progress,
) -> Result<Option<Expansion>> {
    let desired = watch_ahead_window(
        catalog,
        watch_ahead_count(request.watch_ahead_count),
        progress,
    );
    let start = window_start(catalog, &desired);
    let window: HashSet<i64> = desired.iter().map(|e| e.tvdb_id).collect();
    let known: HashSet<i64> = request.episodes.iter().map(|e| e.tvdb_id).collect();
    let caught_up = desired.is_empty();
    // Downloaded window episodes are tracked too, as completed children, so
    // a file deleted before it was watched is not requested again later. So
    // is the last episode once all are watched: its number tells the start
    // when TVDB replaces its id.
    let fresh: Vec<NewEpisode> = desired
        .iter()
        .chain(start.filter(|_| caught_up))
        .filter(|e| !known.contains(&e.tvdb_id))
        .map(|e| {
            let sonarr = by_tvdb.get(&e.tvdb_id);
            NewEpisode {
                tvdb_id: e.tvdb_id,
                season: e.season,
                episode: e.episode,
                title: Some(e.title.clone()),
                air_date: e
                    .air_date
                    .clone()
                    .or_else(|| sonarr.and_then(|s| sonarr_text(s, "airDate"))),
                status: if caught_up || sonarr.is_some_and(|s| truthy(s.get("hasFile"))) {
                    COMPLETED
                } else {
                    APPROVED
                },
            }
        })
        .collect();
    if let Some(start) = start {
        let start = Start {
            tvdb_id: start.tvdb_id,
            watched: caught_up,
        };
        if !save_window(&job.state.db, request, start, &fresh).await? {
            tracing::debug!(
                label = "Episode Request Sync",
                request_id = request.id,
                "The request was edited during the sync; leaving it to the next one"
            );
            return Ok(None);
        }
    }
    additions.extend(
        fresh
            .iter()
            .filter(|e| e.status != COMPLETED)
            .map(|e| e.tvdb_id),
    );
    Ok(Some(Expansion {
        ready: true,
        caught_up,
        inserted: !fresh.is_empty(),
        window: Some(window),
    }))
}

/// `loadPlayedTvdbIdsForSeries`: `None` when the play history couldn't be
/// read. Unknown progress is not "nothing watched": an empty set would move
/// the window back to the first episodes and download them again. Without
/// the series in Jellyfin (gone, or never there) or a linked account only
/// `start` is known.
async fn played_for_series(
    job: &JobCtx,
    user_id: i64,
    series_id: Option<&str>,
    catalog: &[CatalogEpisode],
    start: Option<Start>,
) -> Option<Progress> {
    let recorded = Progress {
        start,
        ..Progress::default()
    };
    let Some(series_id) = series_id.filter(|s| !s.is_empty()) else {
        return Some(recorded);
    };
    let lib = Lib {
        state: &job.state,
        settings: &job.settings,
        user_id,
    };
    let items = match lib.link().await {
        Ok(Link::Linked(linked)) => linked
            .client
            .series_episodes_or_gone(series_id)
            .await
            .map_err(|e| format!("{e:?}")),
        Ok(Link::Code(_)) => return Some(recorded),
        Err(why) => Err(why),
    };
    match items {
        Ok(items) => {
            let items = items.iter().map(PlayedEpisode::from_item).collect();
            Some(Progress::read(catalog, items, start))
        }
        Err(why) => {
            tracing::warn!(
                label = "Watch Ahead",
                user_id,
                jellyfin_series_id = series_id,
                error_message = %why,
                "Failed to load Jellyfin watch progress for watch-ahead"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(tvdb_id: i64, season: i64, episode: i64) -> CatalogEpisode {
        CatalogEpisode {
            tvdb_id,
            season,
            episode,
            title: format!("Episode {episode}"),
            air_date: None,
        }
    }

    fn catalog() -> Vec<CatalogEpisode> {
        vec![
            ep(100, 0, 1),
            ep(101, 1, 1),
            ep(102, 1, 2),
            ep(103, 1, 3),
            ep(201, 2, 1),
        ]
    }

    /// The viewer has played these.
    fn watched(ids: &[i64]) -> Progress {
        Progress {
            played: ids.iter().copied().collect(),
            ..Progress::default()
        }
    }

    /// The ids, seasons and numbers of new children.
    fn placed(fresh: &[NewEpisode]) -> Vec<(i64, i64, i64)> {
        fresh
            .iter()
            .map(|e| (e.tvdb_id, e.season, e.episode))
            .collect()
    }

    #[test]
    fn one_episode_list_fails_nothing() {
        use serde_json::json;
        assert!(
            matches!(usable_episodes(json!([])), Ok(None)),
            "an empty list skips the series"
        );
        assert!(
            usable_episodes(json!({"message": "busy"})).is_err(),
            "so does an answer that isn't a list"
        );
        assert!(
            matches!(usable_episodes(json!([{"id": 1}])), Ok(Some(list)) if list.len() == 1),
            "a list is used"
        );
        assert!(
            expects_episodes(&json!({"statistics": {"totalEpisodeCount": 1180}})),
            "Sonarr counts some"
        );
        assert!(
            !expects_episodes(&json!({"statistics": {"totalEpisodeCount": 0}})),
            "a series without episodes yet"
        );
        let mut missed = HashSet::new();
        assert!(!missed_again(&mut missed, 7), "the first miss waits");
        assert!(missed_again(&mut missed, 7), "the second in a row fails it");
        assert!(!missed_again(&mut missed, 7), "and starts over");
        missed.remove(&7);
        assert!(
            !missed_again(&mut missed, 7),
            "found in between: a miss is a first one again"
        );
    }

    #[test]
    fn revived_episodes_are_fetched_again() {
        let mut child = EpisodeRequestRow {
            status: FAILED,
            monitored_at: Some(String::from("2026-10-01T00:00:00.000Z")),
            unmonitored_at: Some(String::from("2026-10-02T00:00:00.000Z")),
            search_triggered_at: Some(String::from("2026-10-01T00:00:00.000Z")),
            ..EpisodeRequestRow::default()
        };
        revive(&mut child);
        assert_eq!(
            (
                child.status,
                child.monitored_at.as_ref(),
                child.unmonitored_at.as_ref(),
                child.search_triggered_at.as_ref()
            ),
            (APPROVED, None, None, None),
            "requested afresh"
        );
        let monitored_at = child.monitored_at.is_some();
        assert!(
            awaits_monitor(true, false, child.status, monitored_at),
            "monitored once inside the window"
        );
        assert!(
            !removed_externally(false, false, child.status, monitored_at),
            "not taken for one someone removed"
        );
    }

    #[test]
    fn revived_watch_ahead_episodes_keep_to_the_window() {
        assert!(
            revival_wanted(true, true),
            "inside the window: fetched again"
        );
        assert!(
            !revival_wanted(true, false),
            "behind the viewer: left alone"
        );
        assert!(
            revival_wanted(false, false),
            "other requests have no window"
        );
    }

    #[test]
    fn onward_in_another_order_is_aired_order() {
        use serde_json::json;
        // Aired: S1 = 11, 12, 13 and S2 = 21. DVD: S1 = 12, 11, 21 and S2 = 13;
        // 14 (aired S1E4) isn't in the DVD order at all.
        let catalog = vec![
            ep(11, 1, 1),
            ep(12, 1, 2),
            ep(13, 1, 3),
            ep(14, 1, 4),
            ep(21, 2, 1),
        ];
        let dvd = vec![
            json!({"id": 1, "tvdbId": 12, "seasonNumber": 1, "episodeNumber": 1, "hasFile": true}),
            json!({"id": 2, "tvdbId": 11, "seasonNumber": 1, "episodeNumber": 2}),
            json!({"id": 3, "tvdbId": 21, "seasonNumber": 1, "episodeNumber": 3}),
            json!({"id": 4, "tvdbId": 13, "seasonNumber": 2, "episodeNumber": 1}),
        ];
        let by_tvdb: HashMap<i64, &Value> = dvd
            .iter()
            .filter_map(|e| Some((episode_int(e, "tvdbId")?, e)))
            .collect();
        let known: HashSet<i64> = std::iter::once(12).collect();
        let aired = aired_after(&catalog, 12, &by_tvdb, &known).unwrap_or_default();
        assert_eq!(
            placed(&aired),
            vec![(13, 1, 3), (21, 2, 1)],
            "from aired S01E02 on, in aired numbers; nothing the DVD order lacks"
        );
        let by_dvd = sonarr_after(&dvd, 12, &by_tvdb, &known).unwrap_or_default();
        assert_eq!(
            placed(&by_dvd),
            vec![(11, 1, 2), (21, 1, 3), (13, 2, 1)],
            "DVD numbers would add aired S01E01 and store DVD numbers"
        );
        assert!(
            aired_after(&catalog, 99, &by_tvdb, &known).is_err(),
            "an unknown start"
        );
    }

    #[test]
    fn counts_are_clamped() {
        assert_eq!(watch_ahead_count(None), 10, "default");
        assert_eq!(watch_ahead_count(Some(0)), 1, "minimum");
        assert_eq!(watch_ahead_count(Some(99)), 50, "maximum");
    }

    #[test]
    fn window_starts_after_the_last_played_episode() {
        let window = watch_ahead_window(&catalog(), 2, &watched(&[102]));
        let ids: Vec<i64> = window.iter().map(|e| e.tvdb_id).collect();
        assert_eq!(ids, vec![103, 201], "two after the played one");
        let none = watch_ahead_window(&catalog(), 3, &Progress::default());
        assert_eq!(
            none.first().map(|e| e.tvdb_id),
            Some(101),
            "specials skipped"
        );
    }

    /// A case, its recorded start and count, what Jellyfin has as played and
    /// as unwatched, and the window. An episode in neither list was deleted,
    /// or is being watched again.
    type Case<'a> = (&'a str, Option<Start>, i64, &'a [i64], &'a [i64], &'a [i64]);

    #[test]
    fn the_window_follows_the_viewer() {
        let at = |tvdb_id| {
            Some(Start {
                tvdb_id,
                watched: false,
            })
        };
        let past = |tvdb_id| {
            Some(Start {
                tvdb_id,
                watched: true,
            })
        };
        let cases: &[Case<'_>] = &[
            ("nothing recorded", None, 2, &[], &[], &[101, 102]),
            ("watched further", at(102), 2, &[103], &[], &[201]),
            (
                "watched files deleted",
                at(103),
                2,
                &[],
                &[103],
                &[103, 201],
            ),
            ("nothing in Jellyfin", at(103), 2, &[], &[], &[103, 201]),
            ("one watched file left", at(201), 2, &[101], &[], &[201]),
            (
                "a season skipped earlier, the watched files after it deleted",
                at(201),
                1,
                &[],
                &[101, 102],
                &[201],
            ),
            (
                "an episode skipped earlier",
                at(201),
                1,
                &[103],
                &[101, 102],
                &[201],
            ),
            (
                "all marked unwatched, to start over",
                at(201),
                2,
                &[],
                &[101, 102, 103],
                &[101, 102],
            ),
            (
                "marked unwatched from the second on",
                at(201),
                2,
                &[101],
                &[102, 103],
                &[102, 103],
            ),
            (
                "marked unwatched, the earlier ones deleted",
                at(201),
                2,
                &[],
                &[102, 103],
                &[102, 103],
            ),
            (
                "the last one is being watched again",
                at(201),
                2,
                &[101, 102],
                &[],
                &[201],
            ),
            ("caught up", past(201), 1, &[201], &[], &[]),
            ("caught up, the file deleted", past(201), 1, &[], &[], &[]),
            (
                "caught up, then a new episode",
                past(103),
                1,
                &[],
                &[],
                &[201],
            ),
            (
                "caught up, then marked unwatched",
                past(201),
                1,
                &[103],
                &[201],
                &[201],
            ),
        ];
        for (case, start, count, played, unwatched, expected) in cases {
            let progress = Progress {
                played: played.iter().copied().collect(),
                unwatched: unwatched.iter().copied().collect(),
                start: *start,
            };
            let window: Vec<i64> = watch_ahead_window(&catalog(), *count, &progress)
                .iter()
                .map(|e| e.tvdb_id)
                .collect();
            assert_eq!(window, *expected, "{case}");
        }
    }

    #[test]
    fn an_episode_started_again_is_not_marked_unwatched() {
        let item = |id: &str, played: bool, count: i64| {
            Item::parse(
                &serde_json::json!({
                    "Id": id, "ProviderIds": {"Tvdb": id},
                    "UserData": {"Played": played, "PlayCount": count}
                }),
                true,
            )
            .map(|item| PlayedEpisode::from_item(&item))
        };
        let items: Vec<PlayedEpisode> = [
            item("101", true, 1),
            item("102", false, 2),
            item("103", false, 0),
        ]
        .into_iter()
        .flatten()
        .collect();
        assert_eq!(items.len(), 3, "all read");
        let progress = Progress::read(&catalog(), items, None);
        assert_eq!(progress.played, HashSet::from([101]), "played");
        assert_eq!(progress.unwatched, HashSet::from([103]), "never started");
    }

    #[test]
    fn recorded_starts() {
        let mut row = RequestRow {
            requested_by_id: Some(1),
            episode_selection_type: Some(String::from("watchAhead")),
            episode_start_tvdb_id: Some(103),
            episodes: vec![EpisodeRequestRow {
                tvdb_id: 999,
                season_number: 1,
                episode_number: 3,
                ..EpisodeRequestRow::default()
            }],
            ..RequestRow::default()
        };
        let at = |tvdb_id, watched| Some(Start { tvdb_id, watched });
        assert_eq!(
            recorded_start(&row, 1, &catalog()),
            at(103, false),
            "as stored"
        );
        assert_eq!(
            recorded_start(&row, 2, &catalog()),
            None,
            "another viewer's progress"
        );
        row.episode_start_tvdb_id = Some(999);
        assert_eq!(
            recorded_start(&row, 1, &catalog()),
            at(103, false),
            "a replaced TVDB id is found by its number"
        );
        row.episode_end_tvdb_id = Some(999);
        assert_eq!(
            recorded_start(&row, 1, &catalog()),
            at(103, true),
            "watched, under its new id"
        );
        let without = |gone: i64| -> Vec<CatalogEpisode> {
            catalog()
                .into_iter()
                .filter(|e| e.tvdb_id != gone)
                .collect()
        };
        assert_eq!(
            recorded_start(&row, 1, &without(103)),
            at(201, false),
            "the one after it isn't watched"
        );
        row.episode_end_tvdb_id = None;
        row.episodes.iter_mut().for_each(|e| e.season_number = 3);
        assert_eq!(
            recorded_start(&row, 1, &catalog()),
            at(201, true),
            "an announced episode that was dropped: past the last one"
        );
        row.episode_selection_type = Some(String::from("after"));
        assert_eq!(
            recorded_start(&row, 1, &catalog()),
            None,
            "a chosen start isn't progress"
        );
    }

    /// Watch-ahead request 1 of user 1, one episode ahead from 102, and a
    /// job over `settings`; the directory is the caller's to remove.
    async fn watch_ahead_job(
        tag: &str,
        settings: Value,
    ) -> Result<(crate::dbtx::scratch::Scratch, JobCtx, std::path::PathBuf)> {
        use crate::dbtx::scratch;

        let scratch = scratch::sqlite(tag).await?;
        let db = &scratch.db;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (1, 'owner@example.test', '', 2), (2, 'viewer@example.test', '', 2)"#,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (1, 'tv', 55, 3)"#,
                // The viewer had seen 101 before asking for it.
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "episodeSelectionType", "episodeStartTvdbId", "watchAheadCount") VALUES (1, 2, 'tv', 1, 1, 'watchAhead', 102, 1)"#,
            ],
        )
        .await?;
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-{tag}-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        let state = Arc::new(crate::state::AppState::for_tests(db.clone(), &dir)?);
        let settings = Arc::new(crate::settings::Settings::from_file_value(settings, None)?);
        let job = JobCtx::new(state, settings);
        Ok((scratch, job, dir))
    }

    #[tokio::test]
    async fn watched_and_deleted_episodes_are_not_requested_again() -> Result<()> {
        use anyhow::Context as _;

        let (scratch, job, dir) =
            watch_ahead_job("episode-sync-window", serde_json::json!({})).await?;
        let db = &scratch.db;
        let mut catalog = catalog();
        let sonarr = HashMap::new();
        // What the viewer has played, then the recorded start, whether it
        // is watched, and the children.
        let mut seen = Vec::new();
        for (played, announced) in [
            (&[101][..], None),
            (&[102], None),
            (&[], None),
            (&[103, 201], None),
            (&[], None),
            (&[], Some(ep(202, 2, 2))),
        ] {
            catalog.extend(announced);
            let row = db.request_by_id(1).await?.context("request 1")?;
            let progress = Progress {
                start: recorded_start(&row, 1, &catalog),
                ..watched(played)
            };
            let mut additions = HashSet::new();
            slide_window(&job, &row, &sonarr, &mut additions, &catalog, &progress)
                .await?
                .context("nobody edited it")?;
            let row = db.request_by_id(1).await?.context("request 1")?;
            let children: Vec<(i64, i64)> =
                row.episodes.iter().map(|e| (e.tvdb_id, e.status)).collect();
            seen.push((
                row.episode_start_tvdb_id,
                row.episode_end_tvdb_id.is_some(),
                children,
            ));
        }
        std::fs::remove_dir_all(&dir)?;
        assert_eq!(
            seen,
            [
                (Some(102), false, vec![(102, APPROVED)]),
                (Some(103), false, vec![(102, APPROVED), (103, APPROVED)]),
                // Every watched file is deleted: the window stays.
                (Some(103), false, vec![(102, APPROVED), (103, APPROVED)]),
                // Caught up: the last episode is recorded as done.
                (
                    Some(201),
                    true,
                    vec![(102, APPROVED), (103, APPROVED), (201, COMPLETED)]
                ),
                (
                    Some(201),
                    true,
                    vec![(102, APPROVED), (103, APPROVED), (201, COMPLETED)]
                ),
                // Its file is gone when the next one is announced.
                (
                    Some(202),
                    false,
                    vec![
                        (102, APPROVED),
                        (103, APPROVED),
                        (201, COMPLETED),
                        (202, APPROVED)
                    ]
                ),
            ],
            "neither 101 nor the last watched one is requested"
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_edit_during_the_sync_stands() -> Result<()> {
        use anyhow::Context as _;

        let (scratch, job, dir) =
            watch_ahead_job("episode-sync-edited", serde_json::json!({})).await?;
        let db = &scratch.db;
        let original = db.request_by_id(1).await?.context("request 1")?;
        let mut kept = Vec::new();
        for edit in [
            r#"UPDATE "media_request" SET "episodeSelectionType" = 'after', "episodeStartTvdbId" = 201"#,
            r#"UPDATE "media_request" SET "episodeSelectionType" = 'watchAhead', "requestedById" = 2, "episodeStartTvdbId" = 102"#,
            r#"UPDATE "media_request" SET "requestedById" = 1, "episodeStartTvdbId" = 101"#,
            r#"UPDATE "media_request" SET "episodeStartTvdbId" = 102, "watchAheadCount" = 3"#,
            r#"UPDATE "media_request" SET "watchAheadCount" = 1, "status" = 3"#,
        ] {
            crate::dbtx::scratch::run(db, &[edit]).await?;
            let edited = db.request_by_id(1).await?.context("request 1")?;
            // The viewer has played 102 meanwhile.
            let expansion = slide_window(
                &job,
                &original,
                &HashMap::new(),
                &mut HashSet::new(),
                &catalog(),
                &watched(&[102]),
            )
            .await?;
            let now = db.request_by_id(1).await?.context("request 1")?;
            kept.push(
                expansion.is_none()
                    && now.episodes.is_empty()
                    && now.episode_start_tvdb_id == edited.episode_start_tvdb_id,
            );
        }
        std::fs::remove_dir_all(&dir)?;
        assert_eq!(kept, [true; 5], "nothing written over any of the edits");
        Ok(())
    }

    #[tokio::test]
    async fn a_series_gone_from_jellyfin_leaves_the_recorded_start() -> Result<()> {
        use crate::jobs::availability_sync::tests::serve;

        let gone = serve(vec![("/Items", 200, r#"{"Items": []}"#)]).await?;
        // What a reverse proxy answers while Jellyfin is down.
        let down = serve(Vec::new()).await?;
        let start = Some(Start {
            tvdb_id: 103,
            watched: false,
        });
        let mut starts = Vec::new();
        for (tag, port) in [("episode-sync-gone", gone), ("episode-sync-down", down)] {
            let (scratch, job, dir) = watch_ahead_job(
                tag,
                serde_json::json!({
                    "main": {"mediaServerType": 2},
                    "jellyfin": {"ip": "127.0.0.1", "port": port, "useSsl": false, "urlBase": ""}
                }),
            )
            .await?;
            crate::dbtx::scratch::run(
                &scratch.db,
                &[r#"UPDATE "user" SET "jellyfinUserId" = 'u', "jellyfinAuthToken" = 't', "jellyfinDeviceId" = 'd' WHERE "id" = 1"#],
            )
            .await?;
            let progress = played_for_series(&job, 1, Some("series"), &catalog(), start).await;
            std::fs::remove_dir_all(&dir)?;
            starts.push(progress.map(|p| p.start));
        }
        assert_eq!(starts, [Some(start), None], "gone, then unknown");
        Ok(())
    }

    #[test]
    fn requests_are_followed_on_a_server_of_their_quality() {
        use serde_json::json;
        let servers = [
            json!({"id": 1, "isDefault": true, "is4k": false}),
            json!({"id": 2, "isDefault": true, "is4k": true}),
            json!({"id": 3, "isDefault": false, "is4k": true}),
        ];
        let id = |server_id, service_id, four_k| {
            request_server(&servers, server_id, service_id, four_k)
                .and_then(|s| s.get("id"))
                .and_then(Value::as_i64)
        };
        assert_eq!(id(Some(3), Some(2), true), Some(3), "its own server");
        assert_eq!(
            id(Some(1), Some(2), true),
            Some(2),
            "server 1 isn't 4K anymore, so the request went to the default"
        );
        assert_eq!(
            id(Some(1), Some(1), true),
            Some(1),
            "sent there before the server changed"
        );
        assert_eq!(id(Some(1), None, true), Some(2), "not sent yet");
    }

    #[test]
    fn played_ids_from_jellyfin() {
        let items = vec![
            PlayedEpisode {
                tvdb_id: Some(String::from("101")),
                season: None,
                episode: None,
                played: true,
                started: true,
            },
            PlayedEpisode {
                tvdb_id: Some(String::from("999")),
                season: Some(1),
                episode: Some(3),
                played: true,
                started: true,
            },
            PlayedEpisode {
                tvdb_id: None,
                season: Some(2),
                episode: Some(1),
                played: false,
                started: false,
            },
        ];
        let played = played_tvdb_ids(&catalog(), &items);
        let mut ids: Vec<i64> = played.into_iter().collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![101, 103], "by id, then by number");
    }

    fn node_catalog() -> Vec<CatalogEpisode> {
        vec![
            ep(10, 0, 1),
            ep(11, 1, 1),
            ep(12, 1, 2),
            ep(21, 2, 1),
            ep(22, 2, 2),
        ]
    }

    fn window(count: i64, played: &[i64]) -> Vec<i64> {
        watch_ahead_window(&node_catalog(), count, &watched(played))
            .iter()
            .map(|e| e.tvdb_id)
            .collect()
    }

    #[test]
    fn node_watch_ahead_cases() {
        assert_eq!(
            window(2, &[]),
            vec![11, 12],
            "starts from the first episode"
        );
        assert_eq!(
            window(10, &[12]),
            vec![21, 22],
            "slides from the last played"
        );
        assert_eq!(window(2, &[11, 21]), vec![22], "highest watched index");
        assert!(window(10, &[22]).is_empty(), "empty after the last episode");
        assert_eq!(window(1, &[11]), vec![12], "never more than N");
        let items = vec![
            PlayedEpisode {
                tvdb_id: Some(String::from("12")),
                season: None,
                episode: None,
                played: true,
                started: true,
            },
            PlayedEpisode {
                tvdb_id: None,
                season: Some(2),
                episode: Some(1),
                played: true,
                started: true,
            },
            PlayedEpisode {
                tvdb_id: Some(String::from("99")),
                season: Some(1),
                episode: Some(1),
                played: true,
                started: true,
            },
            PlayedEpisode {
                tvdb_id: Some(String::from("22")),
                season: None,
                episode: None,
                played: false,
                started: false,
            },
        ];
        let mut ids: Vec<i64> = played_tvdb_ids(&node_catalog(), &items)
            .into_iter()
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![11, 12, 21], "provider ids, then numbers");
    }

    #[test]
    fn deleted_watch_ahead_episodes_stay_unmonitored() {
        assert!(
            awaits_monitor(true, false, APPROVED, false),
            "missing and never monitored"
        );
        assert!(
            !awaits_monitor(true, false, APPROVED, true),
            "monitored once, then unmonitored by someone else"
        );
        assert!(
            !awaits_monitor(true, false, COMPLETED, false),
            "downloaded, then deleted"
        );
        assert!(
            !awaits_monitor(true, true, APPROVED, false),
            "already has its file"
        );
        assert!(
            !awaits_monitor(false, false, APPROVED, false),
            "behind the window, or not a watch-ahead request"
        );
    }

    #[test]
    fn completed_episodes_are_not_searched_after_deletion() {
        assert!(
            wants_search(false, true, false, APPROVED),
            "monitored, never downloaded"
        );
        assert!(
            !wants_search(false, true, false, COMPLETED),
            "still monitored after its file was deleted"
        );
        assert!(
            !wants_search(true, false, true, COMPLETED),
            "completed children are never searched"
        );
        assert!(
            !wants_search(false, false, false, APPROVED),
            "unmonitored and not kept"
        );
    }

    #[test]
    fn removed_window_episodes() {
        assert!(
            removed_externally(false, false, APPROVED, true),
            "monitored by Foreseerr, then unmonitored without a file"
        );
        assert!(
            removed_externally(false, false, COMPLETED, false),
            "downloaded, then deleted and unmonitored"
        );
        assert!(
            !removed_externally(false, false, APPROVED, false),
            "not monitored yet, so not removed"
        );
        assert!(
            !removed_externally(false, true, APPROVED, true),
            "monitored again in Sonarr"
        );
        assert!(
            !removed_externally(true, false, COMPLETED, true),
            "still has its file"
        );
    }

    #[test]
    fn downloaded_episodes_that_lost_their_file_are_let_go() {
        assert!(
            takes_back_monitor(false, true, COMPLETED, true),
            "monitored by Foreseerr, downloaded, file deleted, still monitored"
        );
        assert!(
            !takes_back_monitor(true, true, COMPLETED, true),
            "still has its file"
        );
        assert!(
            !takes_back_monitor(false, false, COMPLETED, true),
            "the cleanup app unmonitored it already"
        );
        assert!(
            !takes_back_monitor(false, true, APPROVED, true),
            "never downloaded, so still wanted"
        );
        assert!(
            !takes_back_monitor(false, true, COMPLETED, false),
            "monitored by someone else, or again after Foreseerr let it go"
        );
    }

    /// A Sonarr 4 that answers every request with `{}`; its port and the
    /// writes it got (method, path, body).
    async fn fake_sonarr() -> Result<(u16, Arc<Mutex<Vec<(String, String, Value)>>>)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let writes: Arc<Mutex<Vec<(String, String, Value)>>> = Arc::default();
        let log = Arc::clone(&writes);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0_u8; 4096];
                let mut wanted: Option<usize> = None;
                while wanted.is_none_or(|w| buf.len() < w) {
                    match stream.read(&mut chunk).await {
                        Ok(n) if n > 0 => buf.extend_from_slice(chunk.get(..n).unwrap_or_default()),
                        _ => break,
                    }
                    if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(buf.get(..at).unwrap_or_default());
                        let length = head
                            .lines()
                            .filter_map(|l| l.split_once(':'))
                            .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
                            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        wanted = Some(at + 4 + length);
                    }
                }
                let text = String::from_utf8_lossy(&buf).into_owned();
                let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
                let mut line = head.split(' ');
                let method = line.next().unwrap_or_default().to_owned();
                let path = line
                    .next()
                    .unwrap_or_default()
                    .split('?')
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                let answer = if path == "/api" {
                    serde_json::json!({ "current": "v3" })
                } else {
                    if method != "GET" {
                        let body = serde_json::from_str(body).unwrap_or(Value::Null);
                        crate::sync::lock(&log).push((method, path, body));
                    }
                    serde_json::json!({})
                };
                let answer = answer.to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                stream.write_all(reply.as_bytes()).await.ok();
            }
        });
        Ok((port, writes))
    }

    /// What Sonarr was sent (method, path, body).
    type Writes = Vec<(String, String, Value)>;

    /// Syncs of watch-ahead request 1, whose five children are each a case
    /// of [`takes_back_monitor`], after `seed`: one for each of `file_1`,
    /// whether child 1 has its file then. What Sonarr was sent and which
    /// children still have `monitoredAt`.
    ///
    /// `first` is the id of the first child: tests have their own, as
    /// [`LOST`] is shared.
    async fn sync_deleted(
        tag: &str,
        first: i64,
        seed: &[&str],
        file_1: &[bool],
    ) -> Result<(Writes, Vec<bool>)> {
        use crate::dbtx::scratch;
        use anyhow::Context as _;
        use serde_json::json;

        let scratch = scratch::sqlite(tag).await?;
        let db = &scratch.db;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (1, 'owner@example.test', '', 2)"#,
                // No TMDB id, so the run doesn't read the window, which this
                // doesn't need.
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (1, 'tv', 0, 3)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "episodeSelectionType") VALUES (1, 2, 'tv', 1, 1, 'watchAhead')"#,
                &format!(
                    r#"INSERT INTO "episode_request" ("id", "tvdbId", "seasonNumber", "episodeNumber", "status", "requestId") VALUES ({first}, 101, 1, 1, 5, 1), ({first} + 1, 102, 1, 2, 5, 1), ({first} + 2, 103, 1, 3, 5, 1), ({first} + 3, 104, 1, 4, 2, 1), ({first} + 4, 105, 1, 5, 5, 1)"#
                ),
            ],
        )
        .await?;
        scratch::run(db, seed).await?;
        let at = Some(1_789_000_000_000);
        // 3 was downloaded before the request: Foreseerr never monitored it.
        save_child_dates(
            db,
            "monitoredAt",
            &[
                (first, at),
                (first + 1, at),
                (first + 3, at),
                (first + 4, at),
            ],
        )
        .await?;
        save_child_dates(db, "searchTriggeredAt", &[(first + 3, at)]).await?;

        let (port, writes) = fake_sonarr().await?;
        // Sonarr's episode `n` is child `n`'s, TVDB id 100 + n.
        let episode = |n: i64, has_file: bool, monitored: bool| {
            json!({
                "id": 10 + n, "tvdbId": 100 + n, "seasonNumber": 1, "episodeNumber": n,
                "hasFile": has_file, "monitored": monitored,
            })
        };
        let context = |has_file: bool| Context {
            server: json!({"hostname": "127.0.0.1", "port": port, "apiKey": "k", "useSsl": false, "baseUrl": ""}),
            series: json!({"id": 7, "tvdbId": 72227, "status": "continuing"}),
            episodes: vec![
                episode(1, has_file, true),
                episode(2, true, true),
                episode(3, false, true),
                episode(4, false, true),
                episode(5, false, false),
            ],
            prevent_search: false,
        };
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-{tag}-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), "{}")?;
        let state = Arc::new(crate::state::AppState::for_tests(db.clone(), &dir)?);
        let settings = Arc::new(crate::settings::Settings::from_file_value(json!({}), None)?);
        let job = JobCtx::new(Arc::clone(&state), Arc::clone(&settings));
        let lc = Lc { state, settings };
        // Sonarr always answers it is monitored: the runs after it was
        // unmonitored see it monitored again, as if someone had.
        for has_file in file_1 {
            let mut request = lc.load(1).await?.context("request 1")?;
            reconcile(&job, &lc, &mut request, &context(*has_file)).await?;
        }
        std::fs::remove_dir_all(&dir)?;

        let row = db.request_by_id(1).await?.context("request 1")?;
        let monitored = row
            .episodes
            .iter()
            .map(|e| e.monitored_at.is_some())
            .collect();
        let writes = crate::sync::lock(&writes).clone();
        Ok((writes, monitored))
    }

    #[tokio::test]
    async fn deleted_files_are_unmonitored_once() -> Result<()> {
        let (writes, monitored) =
            sync_deleted("episode-sync-deleted", 7000, &[], &[false; 4]).await?;
        assert_eq!(
            writes,
            vec![(
                String::from("PUT"),
                String::from("/api/v3/episode/monitor"),
                serde_json::json!({"episodeIds": [11], "monitored": false})
            )],
            "only the downloaded one Foreseerr monitored, and once"
        );
        assert_eq!(
            monitored,
            [false, true, false, true, true],
            "its monitoredAt cleared, the others kept"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_file_being_upgraded_is_not_taken_for_deleted() -> Result<()> {
        let (writes, monitored) = sync_deleted(
            "episode-sync-upgrade",
            7200,
            &[],
            &[false, true, false, true],
        )
        .await?;
        assert!(
            writes.is_empty(),
            "the file was only gone for one run at a time"
        );
        assert_eq!(
            monitored,
            [true, true, false, true, true],
            "nothing cleared"
        );
        Ok(())
    }

    #[tokio::test]
    async fn deleted_files_of_a_shared_series_stay_monitored() -> Result<()> {
        let (writes, monitored) = sync_deleted(
            "episode-sync-shared",
            7100,
            &[
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById") VALUES (2, 2, 'tv', 1, 1)"#,
            ],
            &[false; 2],
        )
        .await?;
        assert!(
            writes.is_empty(),
            "another approved request may still want the episode"
        );
        assert_eq!(
            monitored,
            [true, true, false, true, true],
            "nothing cleared"
        );
        Ok(())
    }

    #[test]
    fn inactive_when_the_whole_window_was_removed() {
        let set = |ids: &[i64]| ids.iter().copied().collect::<HashSet<i64>>();
        assert!(window_inactive(&set(&[1, 2]), &set(&[1, 2])), "all removed");
        assert!(!window_inactive(&set(&[1, 2]), &set(&[1])), "one left");
        assert!(!window_inactive(&set(&[]), &set(&[])), "empty window");
    }

    #[tokio::test]
    async fn watch_ahead_dates_read_back() -> Result<()> {
        use crate::dbtx::scratch::{self, PENDING_SEASON_ONE};
        use anyhow::Context;

        let scratch = scratch::sqlite("episode-sync-dates").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[r#"INSERT INTO "episode_request" ("id", "tvdbId", "seasonNumber", "episodeNumber", "status", "requestId") VALUES (1, 101, 1, 1, 2, 1), (2, 102, 1, 2, 2, 1)"#],
        )
        .await?;
        let at = 1_790_000_000_123;
        save_child_dates(db, "monitoredAt", &[(1, Some(at)), (2, Some(at))]).await?;
        save_child_dates(db, "unmonitoredAt", &[(1, Some(at))]).await?;
        save_inactive_at(db, 1, Some(at)).await?;
        let row = db.request_by_id(1).await?.context("request 1")?;
        let stamped = Some(iso(at));
        assert_eq!(row.watch_ahead_inactive_at, stamped, "request marked");
        let dates: Vec<_> = row
            .episodes
            .iter()
            .map(|e| (e.monitored_at.clone(), e.unmonitored_at.clone()))
            .collect();
        assert_eq!(
            dates,
            [(stamped.clone(), stamped.clone()), (stamped.clone(), None)],
            "both monitored, the first removed"
        );

        save_child_dates(db, "unmonitoredAt", &[(1, None)]).await?;
        save_inactive_at(db, 1, None).await?;
        let row = db.request_by_id(1).await?.context("request 1")?;
        assert_eq!(row.watch_ahead_inactive_at, None, "request cleared");
        assert!(
            row.episodes.iter().all(|e| e.unmonitored_at.is_none()),
            "episode cleared"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_service_request_doesnt_share_the_series() -> Result<()> {
        use crate::dbtx::scratch;
        use anyhow::Context as _;

        let scratch = scratch::sqlite("episode-sync-service").await?;
        let db = &scratch.db;
        scratch::run(db, &scratch::PENDING_SEASON_ONE).await?;
        scratch::run(db, &scratch::SERVICE_SEASON_ONE).await?;
        scratch::run(db, &[r#"UPDATE "media_request" SET "status" = 2"#]).await?;
        let row = db.request_by_id(1).await?.context("request 1")?;
        assert!(
            !shared_series(db, &row).await?,
            "request 2 is in another Sonarr"
        );
        scratch::run(
            db,
            &[r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById") VALUES (3, 2, 'tv', 1, 1)"#],
        )
        .await?;
        assert!(shared_series(db, &row).await?, "request 3 is in the same");
        Ok(())
    }

    #[tokio::test]
    async fn episode_requests_never_sync_with_a_labelled_server() -> Result<()> {
        use crate::dbtx::scratch;
        use anyhow::Context as _;

        let scratch = scratch::sqlite("episode-sync-labelled").await?;
        let db = &scratch.db;
        scratch::run(db, &scratch::PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[
                r#"UPDATE "media" SET "tvdbId" = 121361"#,
                r#"UPDATE "media_request" SET "status" = 2, "serverId" = 1"#,
            ],
        )
        .await?;
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-episode-sync-labelled-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), "{}")?;
        let (port, _) = fake_sonarr().await?;
        let state = Arc::new(crate::state::AppState::for_tests(db.clone(), &dir)?);
        let lc = |label: &str| -> Result<Lc> {
            Ok(Lc {
                state: Arc::clone(&state),
                settings: Arc::new(crate::settings::Settings::from_file_value(
                    serde_json::json!({"sonarr": [{
                        "id": 1, "hostname": "127.0.0.1", "port": port, "apiKey": "k",
                        "useSsl": false, "baseUrl": "", "is4k": false, "buttonLabel": label,
                    }]}),
                    None,
                )?),
            })
        };
        for (label, asked) in [("Dub", false), ("", true)] {
            let lc = lc(label)?;
            let job = JobCtx::new(Arc::clone(&lc.state), Arc::clone(&lc.settings));
            let mut request = lc.load(1).await?.context("request 1")?;
            if let Some(media) = &mut request.media {
                media.service_id = Some(1);
                media.external_service_id = Some(7);
            }
            // The fake lists no episodes, so asking it is an error.
            let context = sonarr_context(&job, &request, &mut HashMap::new()).await;
            assert_eq!(!matches!(context, Ok(None)), asked, "label {label:?}");
        }
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
