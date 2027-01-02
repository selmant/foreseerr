//! `lib/library.ts`: the library payloads, built from the signed-in user's
//! Jellyfin view and the media table.
//!
//! Every function only reads, so any `Err` (a reason) can still hand the
//! request to Node; the one write, the watch-now skipped-episode cleanup
//! (episodes marked watched on Trakt, played on Jellyfin), is not replayed:
//! once it has run, [`Lib::watch_now`] reports [`WatchNowFail::Failed`].

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use serde_json::{json, Map, Value};

use crate::db::Bind;
use crate::jellyfin::{authorization, hostname, join_all, Item, JellyfinClient, JfError, Job};
use crate::librarymap::{
    apply_play_target, filter_playable, has_play_target, hydrate_library_titles,
    media_url_for_item, next_up_target, num, progress_from_item, quick_targets,
    resolve_series_play_target, resumable, safe_integer, series_of, sxe, title_from_item,
    tmdb_from_providers, versions_of, with_versions, BrowseQuery, JsObj, MediaInfo, MEDIA_COLUMNS,
};
use crate::libraryversions::PlayOrder;
use crate::mediaactions::Env;
use crate::routes::procstate::KeyLock;
use crate::settings::public::truthy;
use crate::settings::Settings;
use crate::skippedepisodes;
use crate::state::AppState;

/// Why [`Lib::watch_now`] built no answer.
#[derive(Debug)]
pub enum WatchNowFail {
    /// Nothing written yet: Node may answer.
    Forward(String),
    /// After the skipped-episode cleanup ran: answered here, not replayed.
    Failed(String),
}

/// One series' episode lookup: title index, series id, result.
type EpisodeLookup<'a> = (usize, &'a str, Result<Vec<Item>, JfError>);

/// `PLAY_TARGET_CONCURRENCY`.
const PLAY_TARGET_CONCURRENCY: usize = 4;
const SHELF_SIZE: usize = 16;

/// `watchNowCleanupLock`: one watch-now build at a time per user while the
/// skipped-episode cleanup can write.
static WATCH_NOW_CLEANUP_LOCK: LazyLock<KeyLock> = LazyLock::new(KeyLock::default);

/// A failed Jellyfin call.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Failure {
    status: Option<u16>,
    message: String,
}

/// Split a Jellyfin result into what Node would see (a value or a thrown
/// error) and what it might not (`Err`, so Node answers).
fn sure<T>(result: Result<T, JfError>) -> Result<Result<T, Failure>, String> {
    match result {
        Ok(value) => Ok(Ok(value)),
        Err(JfError::Failed { status, message }) => Ok(Err(Failure { status, message })),
        Err(JfError::Unsure(why)) => Err(why),
    }
}

/// `createUserJellyfinClient`'s result.
#[derive(Debug)]
pub enum Link {
    /// The user's client.
    Linked(Box<Linked>),
    /// `not_linked` or `unsupported_media_server`.
    Code(&'static str),
}

/// A linked user.
#[derive(Debug)]
pub struct Linked {
    /// The client acting as the user.
    pub client: JellyfinClient,
    /// `user.settings.autoCompleteSkippedEpisodeEndings === true`.
    pub auto_complete: bool,
    /// `skippedEpisodeProgressThreshold(autoCompleteSkippedEpisodeThreshold)`.
    pub skip_threshold: f64,
    /// Which version of a title the user is offered first.
    pub order: PlayOrder,
}

/// Titles with what Play starts, and the episodes among those that were
/// listed without their versions.
type Enriched = (Vec<JsObj>, Vec<String>);

/// The image route's result.
#[derive(Debug)]
pub enum ImageOutcome {
    /// The bytes and their content type.
    Image(bytes::Bytes, String),
    /// `next({ status, message })`.
    Error(u16, &'static str),
}

/// One page of `/library/available` or `/library/browse`.
#[derive(Debug)]
pub struct Page {
    /// The titles.
    pub results: Vec<Value>,
    /// `total`.
    pub total: f64,
    /// `code`, when there is one.
    pub code: Option<&'static str>,
}

impl Page {
    const fn empty(code: &'static str) -> Self {
        Self {
            results: Vec::new(),
            total: 0.0,
            code: Some(code),
        }
    }
}

fn to_f64(n: i64) -> f64 {
    n.to_string().parse().unwrap_or(0.0)
}

fn values(titles: &[JsObj]) -> Vec<Value> {
    titles.iter().map(JsObj::to_value).collect()
}

/// The library work for one signed-in user.
#[derive(Debug)]
pub struct Lib<'a> {
    /// Shared state (database, outgoing client, version).
    pub state: &'a AppState,
    /// settings.json as this request sees it.
    pub settings: &'a Settings,
    /// `req.user.id`.
    pub user_id: i64,
}

impl Lib<'_> {
    /// `createUserJellyfinClient`.
    ///
    /// # Errors
    ///
    /// Database errors and credentials that can't be sent as Node would.
    pub async fn link(&self) -> Result<Link, String> {
        if self
            .settings
            .get("/main/mediaServerType")
            .and_then(Value::as_i64)
            != Some(2)
        {
            return Ok(Link::Code("unsupported_media_server"));
        }
        let rows = self
            .state
            .db
            .rows(
                r#"SELECT u."jellyfinUserId" AS "jellyfinUserId", u."jellyfinAuthToken" AS "jellyfinAuthToken", u."jellyfinDeviceId" AS "jellyfinDeviceId", s."autoCompleteSkippedEpisodeEndings" AS "autoComplete", s."autoCompleteSkippedEpisodeThreshold" AS "skipThreshold", s."playVersion" AS "playVersion" FROM "user" u LEFT JOIN "user_settings" s ON s."userId" = u."id" WHERE u."id" = ?1"#,
                &[Bind::Int(self.user_id)],
            )
            .await
            .map_err(|e| format!("loading the Jellyfin link failed: {e:#}"))?;
        let Some(row) = rows.first() else {
            return Ok(Link::Code("not_linked"));
        };
        let text = |key: &str| {
            row.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };
        let (Some(user_id), Some(token), Some(device_id)) = (
            text("jellyfinUserId"),
            text("jellyfinAuthToken"),
            text("jellyfinDeviceId"),
        ) else {
            return Ok(Link::Code("not_linked"));
        };
        let auto_complete = match row.get("autoComplete") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_i64() == Some(1),
            _ => false,
        };
        let client = JellyfinClient::new(
            self.state.outbound.clone(),
            hostname(self.settings),
            &authorization(token, device_id, &self.state.version.version),
            user_id.to_owned(),
        )?;
        Ok(Link::Linked(Box::new(Linked {
            client,
            auto_complete,
            skip_threshold: skippedepisodes::progress_threshold(row.get("skipThreshold")),
            order: PlayOrder::new(self.settings, text("playVersion")),
        })))
    }

    /// `resolveMediaRows`: each item's media row by Jellyfin id (item or
    /// series), else by TMDB id. Node reads the rows unordered; here they
    /// come by id, so when rows share an id the newest one's Jellyfin id
    /// wins (later rows overwrite) and the oldest one's TMDB id (`find`).
    async fn media_rows(&self, items: &[Item]) -> Result<HashMap<String, MediaInfo>, String> {
        let mut ids: Vec<&str> = Vec::new();
        for item in items {
            for id in [Some(item.id()), item.str("SeriesId")]
                .into_iter()
                .flatten()
            {
                if !id.is_empty() && !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        let mut by_jellyfin: HashMap<String, MediaInfo> = HashMap::new();
        if !ids.is_empty() {
            let placeholders = (1..=ids.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                r#"SELECT {MEDIA_COLUMNS} FROM "media" m WHERE m."jellyfinMediaId" IN ({placeholders}) OR m."jellyfinMediaId4k" IN ({placeholders}) ORDER BY m."id" ASC"#
            );
            let binds: Vec<Bind> = ids.iter().map(|id| Bind::Text((*id).to_owned())).collect();
            let rows = self
                .state
                .db
                .rows(&sql, &binds)
                .await
                .map_err(|e| format!("loading media by Jellyfin id failed: {e:#}"))?;
            for row in &rows {
                let media = MediaInfo::from_row(row, self.settings)?;
                for key in [&media.jellyfin_media_id, &media.jellyfin_media_id4k]
                    .into_iter()
                    .flatten()
                    .filter(|k| !k.is_empty())
                {
                    by_jellyfin.insert(key.clone(), media.clone());
                }
            }
        }
        let mut item_media: HashMap<String, MediaInfo> = HashMap::new();
        let mut lookups: Vec<(i64, &'static str, &str)> = Vec::new();
        for item in items {
            let series = item.str("SeriesId").filter(|s| !s.is_empty());
            let found = by_jellyfin
                .get(item.id())
                .or_else(|| series.and_then(|s| by_jellyfin.get(s)));
            if let Some(media) = found {
                item_media.insert(item.id().to_owned(), media.clone());
            }
        }
        for item in items {
            if item_media.contains_key(item.id()) {
                continue;
            }
            if let Some(tmdb_id) = tmdb_from_providers(item)? {
                let media_type = if item.is("Movie") { "movie" } else { "tv" };
                lookups.push((tmdb_id, media_type, item.id()));
            }
        }
        if lookups.is_empty() {
            return Ok(item_media);
        }
        let mut tmdb_ids: Vec<i64> = Vec::new();
        for (id, _, _) in &lookups {
            if !tmdb_ids.contains(id) {
                tmdb_ids.push(*id);
            }
        }
        let list = tmdb_ids
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            r#"SELECT {MEDIA_COLUMNS} FROM "media" m WHERE m."tmdbId" IN ({list}) ORDER BY m."id" ASC"#
        );
        let rows = self
            .state
            .db
            .rows(&sql, &[])
            .await
            .map_err(|e| format!("loading related media failed: {e:#}"))?;
        let related = rows
            .iter()
            .map(|row| MediaInfo::from_row(row, self.settings))
            .collect::<Result<Vec<_>, _>>()?;
        for (tmdb_id, media_type, item_id) in lookups {
            if let Some(media) = related
                .iter()
                .find(|m| m.tmdb_id == tmdb_id && m.media_type == media_type)
            {
                item_media.insert(item_id.to_owned(), media.clone());
            }
        }
        Ok(item_media)
    }

    /// `mapJellyfinItemsToLibraryTitles`.
    ///
    /// # Errors
    ///
    /// Database errors and shapes Node has to judge.
    pub async fn map_titles(
        &self,
        items: &[Item],
        order: &PlayOrder,
    ) -> Result<Vec<JsObj>, String> {
        let media = self.media_rows(items).await?;
        items
            .iter()
            .map(|item| title_from_item(item, media.get(item.id()), order, self.settings))
            .collect()
    }

    /// `enrichSeriesPlayTargets`.
    async fn enrich(
        &self,
        Linked { client, order, .. }: &Linked,
        titles: Vec<JsObj>,
        lists: Option<(&[Item], &[Item])>,
        resolve_missing: bool,
    ) -> Result<Enriched, String> {
        if titles.iter().all(has_play_target) {
            return Ok((titles, Vec::new()));
        }
        let fetched;
        let (resume, next_up): (&[Item], &[Item]) = if let Some(lists) = lists {
            lists
        } else {
            let resume = sure(client.resume_items(32).await)?.unwrap_or_default();
            let next = sure(client.next_up(48, None).await)?.unwrap_or_default();
            fetched = (resume, next);
            (&fetched.0, &fetched.1)
        };
        let mut titles = quick_targets(titles, (resume, next_up), order, self.settings);
        let mut unread = Vec::new();
        if !resolve_missing {
            return Ok((titles, unread));
        }
        let missing: Vec<(usize, String)> = titles
            .iter()
            .enumerate()
            .filter(|(_, title)| !has_play_target(title))
            .map(|(i, title)| (i, series_of(title)))
            .collect();
        for chunk in missing.chunks(PLAY_TARGET_CONCURRENCY) {
            let jobs: Vec<Job<'_, EpisodeLookup<'_>>> = chunk
                .iter()
                .map(|(i, series)| {
                    let job: Job<'_, _> = Box::pin(async move {
                        (*i, series.as_str(), client.series_episodes(series).await)
                    });
                    job
                })
                .collect();
            for (index, series, result) in join_all(jobs).await {
                let Some(title) = titles.get_mut(index) else {
                    continue;
                };
                title.put("jellyfinSeriesId", Value::from(series));
                match sure(result)? {
                    Ok(episodes) => {
                        let refs: Vec<&Item> = episodes.iter().collect();
                        let resumed: Vec<&Item> = resume
                            .iter()
                            .filter(|e| e.str("SeriesId") == Some(series))
                            .collect();
                        let target = resolve_series_play_target(series, &refs, &resumed);
                        if let Some((target, episode)) = &target {
                            if episode.raw("MediaSources").is_none() {
                                unread.push(target.play_item_id.clone());
                            }
                        }
                        apply_play_target(title, target, order, self.settings);
                    }
                    Err(failure) => tracing::debug!(
                        "Failed to resolve series play target {series}: {}",
                        failure.message
                    ),
                }
            }
        }
        Ok((titles, unread))
    }

    /// [`enrich`](Self::enrich), then read the versions still missing, all
    /// at once. A list of every episode of a series doesn't ask for them.
    async fn enrich_whole(
        &self,
        linked: &Linked,
        titles: Vec<JsObj>,
        lists: Option<(&[Item], &[Item])>,
    ) -> Result<Vec<JsObj>, String> {
        let (titles, unread) = self.enrich(linked, titles, lists, true).await?;
        let titles = filter_playable(titles);
        let items = self.read_items(&linked.client, &unread).await?;
        Ok(with_versions(titles, &items, &linked.order, self.settings))
    }

    /// The items with these ids; none when Jellyfin doesn't answer, as they
    /// only add to what is shown.
    async fn read_items(
        &self,
        client: &JellyfinClient,
        ids: &[String],
    ) -> Result<Vec<Item>, String> {
        Ok(
            sure(client.items_data(ids).await)?.unwrap_or_else(|failure| {
                tracing::debug!(
                    "Failed to load library items from Jellyfin: {}",
                    failure.message
                );
                Vec::new()
            }),
        )
    }

    /// `buildForgottenRequestsShelf(userId, limit)`.
    async fn forgotten_requests(&self, limit: usize) -> Result<Vec<JsObj>, String> {
        let sql = format!(
            r#"SELECT r."is4k" AS "is4k", m."status4k" AS "status4k", {MEDIA_COLUMNS} FROM "media_request" r LEFT JOIN "media" m ON m."id" = r."mediaId" WHERE r."requestedById" = ?1 AND r."isServiceRequest" = false AND r."status" IN (2, 5) AND ((NOT r."is4k" AND m."status" IN (5, 4) AND m."jellyfinMediaId" IS NOT NULL) OR (r."is4k" AND m."status4k" IN (5, 4) AND m."jellyfinMediaId4k" IS NOT NULL)) ORDER BY r."updatedAt" DESC, r."id" ASC LIMIT {}"#,
            limit * 2
        );
        let rows = self
            .state
            .db
            .rows(&sql, &[Bind::Int(self.user_id)])
            .await
            .map_err(|e| format!("loading forgotten requests failed: {e:#}"))?;
        let mut titles = Vec::new();
        let mut seen: Vec<i64> = Vec::new();
        for row in &rows {
            let media = MediaInfo::from_row(row, self.settings)?;
            if seen.contains(&media.id) {
                continue;
            }
            seen.push(media.id);
            let is4k = match row.get("is4k") {
                Some(Value::Bool(b)) => *b,
                Some(Value::Number(n)) => n.as_i64() != Some(0),
                _ => false,
            };
            let preferred = if is4k {
                &media.jellyfin_media_id4k
            } else {
                &media.jellyfin_media_id
            };
            let Some(item_id) = preferred
                .clone()
                .or_else(|| media.jellyfin_media_id.clone())
                .or_else(|| media.jellyfin_media_id4k.clone())
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            let movie = media.media_type == "movie";
            let mut title = JsObj::default();
            title.put("mediaId", Value::from(media.id));
            title.put("tmdbId", Value::from(media.tmdb_id));
            title.put("mediaType", Value::from(if movie { "movie" } else { "tv" }));
            title.put("jellyfinItemId", Value::from(item_id.as_str()));
            title.set(
                "jellyfinSeriesId",
                (media.media_type == "tv").then(|| Value::from(item_id.as_str())),
            );
            // A movie plays its own item; a series gets an episode in `enrich`.
            title.set("playItemId", movie.then(|| Value::from(item_id.as_str())));
            title.put(
                "status",
                if is4k {
                    row.get("status4k").cloned().unwrap_or_default()
                } else {
                    Value::from(media.status)
                },
            );
            titles.push(title);
            if titles.len() >= limit {
                break;
            }
        }
        Ok(titles)
    }

    /// The enabled show libraries, for the latest-episode lookups.
    fn tv_library_ids(&self) -> Result<Vec<String>, String> {
        let libraries = match self.settings.get("/jellyfin/libraries") {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(Value::Array(libraries)) => libraries,
            Some(_) => return Err(String::from("jellyfin.libraries isn't a list")),
        };
        let mut ids = Vec::new();
        for library in libraries {
            if !library.is_object() {
                return Err(String::from("a jellyfin library entry isn't an object"));
            }
            if !truthy(library.get("enabled"))
                || library.get("type").and_then(Value::as_str) != Some("show")
            {
                continue;
            }
            match library.get("id") {
                Some(Value::String(id)) => {
                    if !id.is_empty() {
                        ids.push(id.clone());
                    }
                }
                None | Some(Value::Null) => {}
                Some(_) => return Err(String::from("a library id that isn't a string")),
            }
        }
        Ok(ids)
    }

    /// `buildWatchNowResponse`. With `autoCompleteSkippedEpisodeEndings`
    /// on, the resume list goes through the skipped-episode cleanup first,
    /// and the whole build runs one at a time per user
    /// (`watchNowCleanupLock`).
    ///
    /// # Errors
    ///
    /// A reason for Node to answer, or one to answer here once the cleanup
    /// has run.
    pub async fn watch_now(&self) -> Result<Value, WatchNowFail> {
        let linked = match self.link().await.map_err(WatchNowFail::Forward)? {
            Link::Code(code) => return Ok(json!({"shelves": [], "code": code})),
            Link::Linked(linked) => linked,
        };
        let _cleanup_lock = if linked.auto_complete {
            Some(WATCH_NOW_CLEANUP_LOCK.acquire(self.user_id).await)
        } else {
            None
        };
        let client = &linked.client;
        let libraries = self.tv_library_ids().map_err(WatchNowFail::Forward)?;
        let mut jobs: Vec<Job<'_, Result<Vec<Item>, JfError>>> = vec![
            Box::pin(client.resume_items(16)),
            Box::pin(client.latest_items(16)),
            Box::pin(client.next_up(48, None)),
        ];
        if libraries.is_empty() {
            jobs.push(Box::pin(client.latest_episodes(SHELF_SIZE, None)));
        } else {
            for id in libraries {
                jobs.push(Box::pin(client.latest_episodes(SHELF_SIZE, Some(id))));
            }
        }
        let mut lists = Vec::new();
        let mut failures = Vec::new();
        for result in join_all(jobs).await {
            match sure(result).map_err(WatchNowFail::Forward)? {
                Ok(items) => lists.push(Some(items)),
                Err(failure) => {
                    failures.push(failure.message);
                    lists.push(None);
                }
            }
        }
        if !failures.is_empty() {
            tracing::error!(
                "Failed to load some Jellyfin watch-now sources: {}",
                failures.join("; ")
            );
        }
        let mut lists = lists.into_iter();
        let mut resume = lists.next().flatten().unwrap_or_default();
        if linked.auto_complete {
            let env = Env {
                state: self.state,
                settings: Arc::new(self.settings.clone()),
                user: self.user_id,
            };
            let deps = skippedepisodes::Live::new(env, client);
            resume =
                skippedepisodes::cleanup(self.user_id, &deps, resume, linked.skip_threshold).await;
        }
        let cleaned = linked.auto_complete;
        self.watch_now_shelves(&linked, resume, lists, &failures)
            .await
            .map_err(|why| {
                if cleaned {
                    WatchNowFail::Failed(why)
                } else {
                    WatchNowFail::Forward(why)
                }
            })
    }

    /// The watch-now shelves from the resume list (cleaned up) and the
    /// remaining source lists; `failures` are the sources that failed.
    async fn watch_now_shelves(
        &self,
        linked: &Linked,
        resume: Vec<Item>,
        mut lists: impl Iterator<Item = Option<Vec<Item>>>,
        failures: &[String],
    ) -> Result<Value, String> {
        let latest = lists.next().flatten().unwrap_or_default();
        let next_up = lists.next().flatten().unwrap_or_default();
        let latest_episodes = latest_episodes(lists.flatten())?;
        let (continuing, recent, recent_episodes, forgotten) = tokio::join!(
            self.episode_titles(linked, &resume),
            self.recently_added(linked, &latest, &resume, &next_up),
            self.episode_titles(linked, &latest_episodes),
            self.ready_to_watch(linked, &resume, &next_up)
        );
        let shelves: Vec<Value> = [
            ("continue", "Continue Watching", continuing?),
            ("recent", "Recently Added", recent?),
            (
                "recent-episodes",
                "Recently Added Episodes",
                recent_episodes?,
            ),
            ("forgotten", "Ready to Watch", forgotten?),
        ]
        .into_iter()
        .filter(|(_, _, items)| !items.is_empty())
        .map(|(id, title, items)| json!({"id": id, "title": title, "items": values(&items)}))
        .collect();
        if !failures.is_empty() {
            return Ok(json!({"shelves": shelves, "code": "server_unreachable"}));
        }
        Ok(json!({ "shelves": shelves }))
    }

    async fn recently_added(
        &self,
        linked: &Linked,
        latest: &[Item],
        resume: &[Item],
        next_up: &[Item],
    ) -> Result<Vec<JsObj>, String> {
        let titles = self.map_titles(latest, &linked.order).await?;
        self.enrich_whole(linked, titles, Some((resume, next_up)))
            .await
    }

    async fn episode_titles(
        &self,
        Linked { client, order, .. }: &Linked,
        episodes: &[Item],
    ) -> Result<Vec<JsObj>, String> {
        let mut titles = self.map_titles(episodes, order).await?;
        let mut series_ids: Vec<String> = Vec::new();
        for title in &titles {
            if truthy(title.get("tmdbId")) {
                continue;
            }
            if let Some(series) = title.str("jellyfinSeriesId").filter(|s| !s.is_empty()) {
                if !series_ids.iter().any(|s| s == series) {
                    series_ids.push(series.to_owned());
                }
            }
        }
        if series_ids.is_empty() {
            return Ok(titles);
        }
        let parents = sure(client.items_data(&series_ids).await)?.unwrap_or_default();
        for title in &mut titles {
            if truthy(title.get("tmdbId")) {
                continue;
            }
            if let Some(parent) = parents
                .iter()
                .find(|item| Some(item.id()) == title.str("jellyfinSeriesId"))
            {
                title.set("tmdbId", tmdb_from_providers(parent)?.map(Value::from));
            }
        }
        Ok(titles)
    }

    async fn ready_to_watch(
        &self,
        linked: &Linked,
        resume: &[Item],
        next_up: &[Item],
    ) -> Result<Vec<JsObj>, String> {
        let base = self.forgotten_requests(SHELF_SIZE * 2).await?;
        let mut titles = self
            .hydrate_playable(linked, base, Some((resume, next_up)))
            .await?;
        titles.truncate(SHELF_SIZE);
        Ok(titles)
    }

    async fn hydrate_playable(
        &self,
        linked: &Linked,
        titles: Vec<JsObj>,
        lists: Option<(&[Item], &[Item])>,
    ) -> Result<Vec<JsObj>, String> {
        // Resolve playback first so a single batch can fetch both the
        // catalog metadata and any episode versions missing from the lists.
        let (titles, unread) = self.enrich(linked, titles, lists, true).await?;
        let titles = filter_playable(titles);
        let ids = titles
            .iter()
            .filter_map(|t| t.str("jellyfinItemId").map(str::to_owned))
            .chain(unread)
            .collect::<Vec<_>>();
        let items = self.read_items(&linked.client, &ids).await?;
        let titles = hydrate_library_titles(titles, &items, self.settings);
        Ok(with_versions(titles, &items, &linked.order, self.settings))
    }

    /// `listAvailableLibrary`.
    ///
    /// # Errors
    ///
    /// Reasons for Node to answer.
    pub async fn available(
        &self,
        take: i64,
        skip: i64,
        media_type: Option<&'static str>,
        query: Option<&str>,
    ) -> Result<Page, String> {
        let query = query
            .map(crate::jellyfin::js_trim)
            .filter(|q| !q.is_empty());
        let linked = match self.link().await? {
            Link::Code(code) => return Ok(Page::empty(code)),
            Link::Linked(linked) => linked,
        };
        let client = &linked.client;
        let numeric = query.filter(|q| q.bytes().all(|b| b.is_ascii_digit()));
        if let (Some(q), None) = (query, numeric) {
            let (items, total) = match sure(client.search(q, take, skip, media_type).await)? {
                Ok(items) => items,
                Err(failure) => {
                    tracing::error!("Failed to search Jellyfin library: {}", failure.message);
                    return Ok(Page::empty("server_unreachable"));
                }
            };
            let titles = self.map_titles(&items, &linked.order).await?;
            let mapped = self.enrich_whole(&linked, titles, None).await?;
            return Ok(Page {
                total,
                results: values(&mapped),
                code: None,
            });
        }
        let mut filter = String::from(
            r#"((m."status" IN (5, 4) AND m."jellyfinMediaId" IS NOT NULL) OR (m."status4k" IN (5, 4) AND m."jellyfinMediaId4k" IS NOT NULL))"#,
        );
        let mut binds = Vec::new();
        if let Some(media_type) = media_type {
            binds.push(Bind::Text(media_type.to_owned()));
            filter = format!(r#"{filter} AND m."mediaType" = ?{}"#, binds.len());
        }
        if let Some(q) = numeric {
            let tmdb_id = q
                .parse::<i64>()
                .ok()
                .and_then(|n| safe_integer(to_f64(n)))
                .ok_or_else(|| String::from("a numeric q beyond safe integers"))?;
            binds.push(Bind::Int(tmdb_id));
            filter = format!(r#"{filter} AND m."tmdbId" = ?{}"#, binds.len());
        }
        let db = &self.state.db;
        let total = db
            .scalar(
                &format!(r#"SELECT COUNT(*) FROM "media" m WHERE {filter}"#),
                &binds,
            )
            .await
            .map_err(|e| format!("counting available media failed: {e:#}"))?;
        let rows = db
            .rows(
                &format!(
                    r#"SELECT m."status4k" AS "status4k", {MEDIA_COLUMNS} FROM "media" m WHERE {filter} ORDER BY m."mediaAddedAt" DESC NULLS LAST, m."updatedAt" DESC, m."id" DESC LIMIT {take} OFFSET {skip}"#
                ),
                &binds,
            )
            .await
            .map_err(|e| format!("listing available media failed: {e:#}"))?;
        let mut titles = Vec::new();
        for row in &rows {
            let media = MediaInfo::from_row(row, self.settings)?;
            let standard = matches!(media.status, 4 | 5) && media.jellyfin_media_id.is_some();
            let item_id = if standard {
                media.jellyfin_media_id
            } else {
                media.jellyfin_media_id4k
            }
            .unwrap_or_default();
            let movie = media.media_type == "movie";
            let mut title = JsObj::default();
            title.put("mediaId", Value::from(media.id));
            title.put("tmdbId", Value::from(media.tmdb_id));
            title.put("mediaType", Value::from(if movie { "movie" } else { "tv" }));
            title.put("jellyfinItemId", Value::from(item_id.as_str()));
            title.set(
                "jellyfinSeriesId",
                (media.media_type == "tv").then(|| Value::from(item_id.as_str())),
            );
            // A movie plays its own item; a series gets an episode in `enrich`.
            title.set("playItemId", movie.then(|| Value::from(item_id.as_str())));
            title.put(
                "status",
                if standard {
                    Value::from(media.status)
                } else {
                    row.get("status4k").cloned().unwrap_or_default()
                },
            );
            titles.push(title);
        }
        let enriched = self.hydrate_playable(&linked, titles, None).await?;
        Ok(Page {
            results: values(&enriched),
            total: to_f64(total),
            code: None,
        })
    }

    /// `listBrowseLibrary`.
    ///
    /// # Errors
    ///
    /// Reasons for Node to answer.
    pub async fn browse(&self, query: &BrowseQuery) -> Result<Page, String> {
        let linked = match self.link().await? {
            Link::Code(code) => return Ok(Page::empty(code)),
            Link::Linked(linked) => linked,
        };
        let year = crate::clock::Utc::now().year;
        let params = crate::librarymap::browse_params(query, linked.client.user_id(), year)?;
        let mut activity = HashMap::new();
        let result = if query.sort == "lastPlayed" && query.media_type != Some("movie") {
            activity_page(&linked.client, params, query, &mut activity).await
        } else {
            linked.client.browse(&params).await
        };
        match sure(result)? {
            Ok((items, total)) => {
                let mut titles = self.map_titles(&items, &linked.order).await?;
                for (item, title) in items.iter().zip(&mut titles) {
                    if let Some(date) = activity.get(item.id()) {
                        title.put("lastPlayedAt", Value::from(date.as_str()));
                    }
                    // A paused first episode has no completed episodes yet.
                    if query.watched == Some("inProgress") && item.is("Series") {
                        title.put("inProgress", Value::Bool(true));
                    }
                }
                Ok(Page {
                    results: values(&titles),
                    total,
                    code: None,
                })
            }
            Err(failure) => {
                tracing::error!("Failed to browse Jellyfin library: {}", failure.message);
                Ok(Page::empty("server_unreachable"))
            }
        }
    }

    /// `getLibraryFacetsForUser`.
    ///
    /// # Errors
    ///
    /// Reasons for Node to answer.
    pub async fn facets(&self, media_type: Option<&str>) -> Result<Value, String> {
        let linked = match self.link().await? {
            Link::Code(code) => return Ok(json!({"genres": [], "code": code})),
            Link::Linked(linked) => linked,
        };
        match sure(linked.client.facets(media_type).await)? {
            Ok(facets) => {
                let mut out = Map::new();
                out.insert(String::from("genres"), json!(facets.genres));
                out.insert(
                    String::from("audioLanguages"),
                    json!(facets.audio_languages),
                );
                if let Some(min) = facets.year_min {
                    out.insert(String::from("yearMin"), num(min));
                }
                if let Some(max) = facets.year_max {
                    out.insert(String::from("yearMax"), num(max));
                }
                Ok(Value::Object(out))
            }
            Err(failure) => {
                tracing::error!("Failed to load library facets: {}", failure.message);
                Ok(json!({"genres": [], "code": "server_unreachable"}))
            }
        }
    }

    /// `getLibraryItemInspector`.
    ///
    /// # Errors
    ///
    /// Reasons for Node to answer.
    pub async fn inspector(&self, item_id: &str) -> Result<Value, String> {
        let stub = |id: &str, media_type: &str, title: &str, code: &str| json!({"jellyfinItemId": id, "mediaType": media_type, "title": title, "code": code});
        let linked = match self.link().await? {
            Link::Code(code) => return Ok(stub(item_id, "movie", "Title", code)),
            Link::Linked(linked) => linked,
        };
        let client = &linked.client;
        let unreachable = |failure: &Failure| -> Result<Value, String> {
            tracing::error!(
                "Failed to load library inspector {item_id}: {}",
                failure.message
            );
            Ok(stub(item_id, "movie", "Title", "server_unreachable"))
        };
        let item = if let Some(id) = item_id.strip_prefix("tmdb-movie-") {
            sure(client.movie_by_tmdb(id).await)?
        } else {
            match sure(client.item_data(item_id).await)? {
                // Continue Watching lists a half-watched version by its own id.
                Ok(None) => sure(client.version_data(item_id).await)?,
                found => found,
            }
        };
        let item = match item {
            Ok(Some(item)) => item,
            Ok(None) => return Ok(stub(item_id, "movie", "Title", "not_found")),
            Err(failure) => return unreachable(&failure),
        };
        let target_id = match item.str("SeriesId").filter(|s| !s.is_empty()) {
            Some(series) if item.is("Episode") => series.to_owned(),
            _ => item.id().to_owned(),
        };
        let target = if target_id == item.id() {
            item
        } else {
            match sure(client.item_data(&target_id).await)? {
                Ok(Some(target)) => target,
                Ok(None) => return Ok(stub(&target_id, "tv", "Series", "not_found")),
                Err(failure) => return unreachable(&failure),
            }
        };
        let is_series = target.is("Series");
        let series_id = target.id().to_owned();
        let targets = [target];
        if is_series {
            let (mapped, series) = tokio::join!(
                self.map_titles(&targets, &linked.order),
                self.series_detail(&series_id)
            );
            let (mapped, series) = (mapped?, series?);
            let mut title = mapped.first().cloned().unwrap_or_default();
            if series.get("playItemId").is_some() {
                title.set("progressPercent", series.get("progressPercent").cloned());
                title.set(
                    "startPositionTicks",
                    series.get("startPositionTicks").cloned(),
                );
                title.put(
                    "inProgress",
                    Value::Bool(
                        series
                            .get("startPositionTicks")
                            .and_then(Value::as_f64)
                            .is_some_and(|ticks| ticks > 0.0)
                            || series
                                .get("progressPercent")
                                .and_then(Value::as_f64)
                                .is_some_and(|pct| pct > 0.0 && pct < 100.0),
                    ),
                );
            }
            let extras = Extras {
                seasons: series.get("seasons").cloned(),
                play_item_id: series.get("playItemId").cloned(),
                play_url: series.get("playUrl").cloned(),
                subtitle: series.get("subtitle").cloned(),
                start: series.get("startPositionTicks").cloned(),
                versions: series.get("versions").cloned(),
                code: series.get("code").cloned(),
            };
            return Ok(inspector_response(&title, extras));
        }
        let mapped = self.map_titles(&targets, &linked.order).await?;
        let title = mapped.first().cloned().unwrap_or_default();
        let play_url = title
            .str("playItemId")
            .filter(|id| !id.is_empty())
            .and_then(|id| media_url_for_item(self.settings, id))
            .map(Value::from);
        Ok(inspector_response(
            &title,
            Extras {
                play_url,
                ..Extras::default()
            },
        ))
    }

    /// `getLibrarySeriesDetail`.
    ///
    /// # Errors
    ///
    /// Reasons for Node to answer.
    pub async fn series_detail(&self, series_id: &str) -> Result<JsObj, String> {
        let stub = |code: &str| {
            let mut out = JsObj::default();
            out.put("jellyfinSeriesId", Value::from(series_id));
            out.put("title", Value::from("Series"));
            out.put("seasons", json!([]));
            out.put("code", Value::from(code));
            out
        };
        let linked = match self.link().await? {
            Link::Code(code) => return Ok(stub(code)),
            Link::Linked(linked) => linked,
        };
        let client = &linked.client;
        let (seasons, next_up, resume, series_item) = tokio::join!(
            client.seasons(series_id),
            client.next_up(8, Some(series_id)),
            client.resume_items(32),
            client.item_data(series_id)
        );
        let (seasons, next_up, resume, series_item) = (
            sure(seasons)?,
            sure(next_up)?,
            sure(resume)?,
            sure(series_item)?,
        );
        let (Ok(seasons), Ok(series_item)) = (seasons, series_item) else {
            tracing::error!("Failed to load library series detail {series_id}");
            return Ok(stub("server_unreachable"));
        };
        let seasons: Vec<Value> = seasons
            .iter()
            .map(|season| {
                let name = season.str("Name").filter(|n| !n.is_empty()).map_or_else(
                    || {
                        format!(
                            "Season {}",
                            season
                                .int("IndexNumber")
                                .map(|n| n.to_string())
                                .unwrap_or_default()
                        )
                    },
                    str::to_owned,
                );
                let mut out = JsObj::default();
                out.put("jellyfinSeasonId", Value::from(season.id()));
                out.put("name", Value::from(name));
                out.set("indexNumber", season.raw("IndexNumber").cloned());
                out.to_value()
            })
            .collect();
        let Some(series_item) = series_item.filter(|item| item.is("Series")) else {
            return Ok(stub("not_found"));
        };
        let series_title = series_item
            .str("Name")
            .filter(|n| !n.is_empty())
            .unwrap_or("Series")
            .to_owned();
        let episodes;
        let resume = resume.unwrap_or_default();
        let next_up = next_up.unwrap_or_default();
        let mut target = resume
            .iter()
            .find(|e| e.str("SeriesId") == Some(series_id) && e.is("Episode") && resumable(e))
            .or_else(|| {
                next_up
                    .iter()
                    .find(|e| e.str("SeriesId") == Some(series_id))
            })
            .map(next_up_target);
        if target.is_none() {
            match sure(client.series_episodes(series_id).await)? {
                Ok(all) => {
                    episodes = all;
                    let refs: Vec<&Item> = episodes.iter().collect();
                    let resumed: Vec<&Item> = resume
                        .iter()
                        .filter(|e| e.str("SeriesId") == Some(series_id))
                        .collect();
                    target = resolve_series_play_target(series_id, &refs, &resumed);
                }
                Err(failure) => tracing::debug!(
                    "Failed to resolve series rewatch target {series_id}: {}",
                    failure.message
                ),
            }
        }
        let versions = match &target {
            // Found in the list of every episode, which doesn't ask for them.
            Some((target, episode)) if episode.raw("MediaSources").is_none() => {
                let ids = [target.play_item_id.clone()];
                let read = self.read_items(client, &ids).await?;
                read.first()
                    .and_then(|item| versions_of(item, &linked.order, self.settings))
            }
            Some((_, episode)) => versions_of(episode, &linked.order, self.settings),
            None => None,
        };
        let target = target.map(|(target, _)| target);
        let media = self.media_rows(std::slice::from_ref(&series_item)).await?;
        let tmdb_id = media
            .get(series_id)
            .map(|m| m.tmdb_id)
            .or(tmdb_from_providers(&series_item)?);
        let mut out = JsObj::default();
        out.put("jellyfinSeriesId", Value::from(series_id));
        out.set("tmdbId", tmdb_id.map(Value::from));
        out.set(
            "progressPercent",
            target.as_ref().and_then(|t| t.progress).map(num),
        );
        out.put("title", Value::from(series_title));
        out.set(
            "playItemId",
            target
                .as_ref()
                .map(|t| Value::from(t.play_item_id.as_str())),
        );
        out.set(
            "playUrl",
            target
                .as_ref()
                .and_then(|t| media_url_for_item(self.settings, &t.play_item_id))
                .map(Value::from),
        );
        out.set(
            "subtitle",
            target.as_ref().map(|t| Value::from(t.subtitle.as_str())),
        );
        out.set("startPositionTicks", target.and_then(|t| t.start));
        out.put("seasons", Value::Array(seasons));
        out.set("versions", versions);
        Ok(out)
    }

    /// `getLibrarySeasonEpisodes`.
    ///
    /// # Errors
    ///
    /// Reasons for Node to answer.
    pub async fn season_episodes(&self, series_id: &str, season_id: &str) -> Result<Value, String> {
        let stub = |code: &str| json!({"jellyfinSeriesId": series_id, "jellyfinSeasonId": season_id, "episodes": [], "code": code});
        let linked = match self.link().await? {
            Link::Code(code) => return Ok(stub(code)),
            Link::Linked(linked) => linked,
        };
        let items = match sure(
            linked
                .client
                .episodes_and_versions(series_id, season_id)
                .await,
        )? {
            Ok(items) => items,
            Err(failure) => {
                tracing::error!(
                    "Failed to load library season episodes {series_id}/{season_id}: {}",
                    failure.message
                );
                return Ok(stub("server_unreachable"));
            }
        };
        let episodes: Vec<Value> = items
            .iter()
            .map(|item| {
                let mut out = JsObj::default();
                out.put("jellyfinItemId", Value::from(item.id()));
                out.put(
                    "name",
                    Value::from(
                        item.str("Name")
                            .filter(|n| !n.is_empty())
                            .unwrap_or("Episode"),
                    ),
                );
                out.set("indexNumber", item.raw("IndexNumber").cloned());
                out.set("parentIndexNumber", item.raw("ParentIndexNumber").cloned());
                out.set("subtitle", sxe(item).map(Value::from));
                out.set("overview", item.raw("Overview").cloned());
                out.set(
                    "mediaUrl",
                    media_url_for_item(self.settings, item.id()).map(Value::from),
                );
                out.set("progressPercent", progress_from_item(item).map(num));
                out.set(
                    "startPositionTicks",
                    item.user_raw("PlaybackPositionTicks").cloned(),
                );
                out.put(
                    "watched",
                    Value::Bool(
                        item.played() || item.user_num("PlayedPercentage").unwrap_or(0.0) >= 95.0,
                    ),
                );
                if linked.order.named_only_episode(item) {
                    out.put("namedOnly", Value::Bool(true));
                }
                out.set("versions", versions_of(item, &linked.order, self.settings));
                out.to_value()
            })
            .collect();
        Ok(
            json!({"jellyfinSeriesId": series_id, "jellyfinSeasonId": season_id, "episodes": episodes}),
        )
    }

    /// `getLibraryItemImage`, through this process' library image cache.
    ///
    /// # Errors
    ///
    /// Reasons for Node to answer.
    pub async fn image(&self, item_id: &str, primary: bool) -> Result<ImageOutcome, String> {
        if let Some((bytes, content_type)) =
            crate::libraryimagecache::get(self.user_id, item_id, primary)
        {
            return Ok(ImageOutcome::Image(bytes, content_type));
        }
        let linked = match self.link().await? {
            Link::Code(code) => return Ok(ImageOutcome::Error(401, code)),
            Link::Linked(linked) => linked,
        };
        match sure(linked.client.image(item_id, primary).await)? {
            Ok(Some((bytes, content_type))) => {
                crate::libraryimagecache::set(
                    self.user_id,
                    item_id,
                    primary,
                    bytes.clone(),
                    &content_type,
                );
                Ok(ImageOutcome::Image(bytes, content_type))
            }
            Ok(None) => Ok(ImageOutcome::Error(404, "not_found")),
            Err(failure) => {
                tracing::error!(
                    "Failed to proxy library image {item_id}: {}",
                    failure.message
                );
                Ok(ImageOutcome::Error(502, "Failed to load image"))
            }
        }
    }
}

/// Jellyfin stores `LastPlayedDate` on episodes, leaving it empty on series.
/// Read lightweight IDs and dates before paging so movies and shows share
/// one timeline. Only hydrate metadata for the page the user requested.
async fn activity_page(
    client: &JellyfinClient,
    mut params: Vec<(&str, String)>,
    query: &BrowseQuery,
    activity: &mut HashMap<String, String>,
) -> Result<(Vec<Item>, f64), JfError> {
    params.retain(|(name, _)| {
        !matches!(
            *name,
            "Fields" | "SortBy" | "SortOrder" | "StartIndex" | "Limit"
        )
    });
    params.extend([
        ("SortBy", String::from("SortName")),
        ("EnableImages", String::from("false")),
        ("Limit", String::from("500")),
    ]);
    let mut ids = Vec::new();
    let mut dates = HashMap::new();
    let catalog = client.visit_items(params, |item| {
        if let Some(date) = item.user_raw("LastPlayedDate").and_then(Value::as_str) {
            dates.insert(item.id().to_owned(), date.to_owned());
        }
        ids.push(item.id().to_owned());
        true
    });
    let history = client.visit_items(
        vec![
            ("userId", client.user_id().to_owned()),
            ("IncludeItemTypes", String::from("Episode")),
            ("Recursive", String::from("true")),
            ("EnableUserData", String::from("true")),
            ("EnableImages", String::from("false")),
            ("SortBy", String::from("DatePlayed")),
            ("SortOrder", String::from("Descending")),
            ("Limit", String::from("256")),
        ],
        |episode| {
            let Some(date) = episode.user_raw("LastPlayedDate").and_then(Value::as_str) else {
                return false;
            };
            if let Some(series) = episode.str("SeriesId") {
                activity
                    .entry(series.to_owned())
                    .or_insert_with(|| date.to_owned());
            }
            true
        },
    );
    tokio::try_join!(catalog, history)?;
    for (id, date) in dates {
        activity.entry(id).or_insert(date);
    }
    let total = to_f64(i64::try_from(ids.len()).unwrap_or(i64::MAX));
    order_by_activity(&mut ids, activity, query.order == "asc");
    let ids = ids
        .into_iter()
        .skip(usize::try_from(query.skip).unwrap_or(usize::MAX))
        .take(usize::try_from(query.take).unwrap_or(0))
        .collect::<Vec<_>>();
    let mut items = client
        .items_data(&ids)
        .await?
        .into_iter()
        .map(|item| (item.id().to_owned(), item))
        .collect::<HashMap<_, _>>();
    Ok((
        ids.iter().filter_map(|id| items.remove(id)).collect(),
        total,
    ))
}

fn order_by_activity(ids: &mut [String], dates: &HashMap<String, String>, ascending: bool) {
    ids.sort_by_cached_key(|id| {
        let date = dates
            .get(id)
            .and_then(|s| crate::clock::parse_date_millis(s));
        // Leave titles with no activity at the end in either direction.
        (
            date.is_none(),
            date.map(|ms| if ascending { ms } else { ms.saturating_neg() }),
        )
    });
}

/// `latestEpisodes` of `loadWatchNowSources`: the first episode per series
/// across the lists, newest `DateCreated` first, at most 16.
fn latest_episodes(lists: impl Iterator<Item = Vec<Item>>) -> Result<Vec<Item>, String> {
    let mut keyed = lists
        .flatten()
        .map(|item| {
            let ms = match item.str("DateCreated").filter(|d| !d.is_empty()) {
                None => 0,
                Some(date) => crate::clock::parse_date_millis(date)
                    .ok_or_else(|| String::from("a DateCreated of an unusual shape"))?,
            };
            Ok((ms, item))
        })
        .collect::<Result<Vec<_>, String>>()?;
    keyed.sort_by_key(|k| std::cmp::Reverse(k.0));
    let mut seen = HashSet::new();
    Ok(keyed
        .into_iter()
        .map(|(_, item)| item)
        .filter(|item| seen.insert(item.str("SeriesId").unwrap_or_else(|| item.id()).to_owned()))
        .take(SHELF_SIZE)
        .collect())
}

/// The extras `toInspectorResponse` takes.
#[derive(Debug, Default)]
struct Extras {
    seasons: Option<Value>,
    play_url: Option<Value>,
    play_item_id: Option<Value>,
    subtitle: Option<Value>,
    start: Option<Value>,
    code: Option<Value>,
    versions: Option<Value>,
}

/// `toInspectorResponse`.
fn inspector_response(title: &JsObj, extras: Extras) -> Value {
    let field = |key: &str| title.get(key).cloned();
    let mut out = JsObj::default();
    out.set("jellyfinItemId", field("jellyfinItemId"));
    out.set("jellyfinSeriesId", field("jellyfinSeriesId"));
    out.set("mediaType", field("mediaType"));
    out.set("title", field("title"));
    out.set("subtitle", extras.subtitle.or_else(|| field("subtitle")));
    for key in [
        "overview",
        "year",
        "runtimeMinutes",
        "genres",
        "posterUrl",
        "backdropUrl",
        "progressPercent",
        "watched",
        "inProgress",
    ] {
        out.set(key, field(key));
    }
    out.set(
        "startPositionTicks",
        extras.start.or_else(|| field("startPositionTicks")),
    );
    out.set(
        "playItemId",
        extras.play_item_id.or_else(|| field("playItemId")),
    );
    out.set("playUrl", extras.play_url);
    for key in ["mediaUrl", "mediaId", "tmdbId", "status"] {
        out.set(key, field(key));
    }
    out.set("seasons", extras.seasons);
    out.set("code", extras.code);
    out.set("versions", extras.versions.or_else(|| field("versions")));
    out.to_value()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(v: &Value) -> Result<Item, String> {
        Item::parse(v, true).map_err(|e| format!("{e:?}"))
    }

    #[test]
    fn latest_episode_per_series() -> Result<(), String> {
        let lists = vec![
            vec![
                item(
                    &json!({"Id": "a1", "SeriesId": "A", "DateCreated": "2024-01-01T00:00:00.0000000Z"}),
                )?,
                item(
                    &json!({"Id": "a2", "SeriesId": "A", "DateCreated": "2025-01-01T00:00:00.0000000Z"}),
                )?,
            ],
            vec![
                item(
                    &json!({"Id": "b1", "SeriesId": "B", "DateCreated": "2024-06-01T00:00:00.0000000Z"}),
                )?,
                item(&json!({"Id": "c1"}))?,
            ],
        ];
        let ids: Vec<String> = latest_episodes(lists.into_iter())?
            .iter()
            .map(|i| i.id().to_owned())
            .collect();
        assert_eq!(
            ids,
            vec!["a2", "b1", "c1"],
            "newest per series, newest first"
        );
        Ok(())
    }

    #[test]
    fn inspector_key_order() {
        let mut title = JsObj::default();
        title.put("mediaId", Value::from(3));
        title.put("mediaType", Value::from("movie"));
        title.put("jellyfinItemId", Value::from("x"));
        title.put("title", Value::from("T"));
        title.put("watched", Value::Bool(false));
        let out = inspector_response(
            &title,
            Extras {
                play_url: Some(Value::from("u")),
                ..Extras::default()
            },
        );
        assert_eq!(
            out.to_string(),
            r#"{"jellyfinItemId":"x","mediaType":"movie","title":"T","watched":false,"playUrl":"u","mediaId":3}"#,
            "toInspectorResponse order"
        );
    }

    use crate::fakejellyfin::{movie, series, version_of, Kit, DUB};

    /// Two films (the first with two versions), a finished series and a
    /// newer one that is next up, for a linked user who plays `first` first.
    async fn versions_kit(tag: &str, first: Option<&str>) -> anyhow::Result<Kit> {
        let mut items = vec![
            movie(
                "film",
                101,
                "Film (2001)",
                &[
                    ("Film (2001) - Orijinal", 1920),
                    ("Film (2001) - Türkçe Dublaj", 1920),
                ],
            ),
            movie("lone", 102, "Lone (2002)", &[("Lone (2002)", 1920)]),
        ];
        items.extend(series(
            "show",
            201,
            &[&[&[" - Orijinal", " - Türkçe Dublaj"]]],
        ));
        let mut kit = Kit::new(tag, true, items).await?;
        for section in ["radarr", "sonarr"] {
            let servers = json!([{ "id": 0, "isDefault": true }, { "id": 1, "buttonLabel": DUB }]);
            kit.set(section, servers);
        }
        let db = &kit.scratch.db;
        db.execute(
            r#"UPDATE "user" SET "jellyfinAuthToken" = 'token' WHERE "id" = 1"#,
            &[],
        )
        .await?;
        db.execute(
            r#"INSERT INTO "user_settings" ("userId", "playVersion") VALUES (1, ?1)"#,
            &[Bind::OptText(first.map(str::to_owned))],
        )
        .await?;
        Ok(kit)
    }

    /// `versions` as `id=name`, with the id each link opens checked.
    fn versions(title: &Value) -> Option<String> {
        let list = title.get("versions")?.as_array()?;
        let text = |v: &Value, key: &str| {
            v.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let shown = list.iter().map(|version| {
            let id = text(version, "jellyfinItemId");
            let url = text(version, "mediaUrl");
            assert!(url.contains(&format!("details?id={id}&")), "{url}");
            format!("{id}={}", text(version, "name"))
        });
        Some(shown.collect::<Vec<_>>().join(" "))
    }

    /// Each shelf as `id: title ids -> versions`.
    fn shelves(answer: &Value) -> Vec<String> {
        let list = |v: &Value, key: &str| {
            v.get(key)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        let mut out = Vec::new();
        for shelf in list(answer, "shelves") {
            for title in list(&shelf, "items") {
                let text = |v: &Value, key: &str| {
                    v.get(key).and_then(Value::as_str).unwrap_or("-").to_owned()
                };
                out.push(format!(
                    "{}: {} plays {}, {}",
                    text(&shelf, "id"),
                    text(&title, "jellyfinItemId"),
                    text(&title, "playItemId"),
                    versions(&title).unwrap_or_else(|| "one version".to_owned())
                ));
            }
        }
        out
    }

    #[tokio::test]
    async fn the_shelves_offer_every_version() -> anyhow::Result<()> {
        let kit = versions_kit("library-versions", Some(DUB)).await?;
        kit.scratch
            .db
            .execute(
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "jellyfinMediaId") VALUES (1, 'movie', 101, 5, 'film'), (2, 'tv', 201, 5, 'show')"#,
                &[],
            )
            .await?;
        kit.scratch
            .db
            .execute(
                r#"INSERT INTO "media_request" ("status", "type", "mediaId", "requestedById") VALUES (5, 'movie', 1, 1), (5, 'tv', 2, 1)"#,
                &[],
            )
            .await?;
        // The original is half watched: it stays first where it resumes.
        let film = movie(
            "other",
            103,
            "Other (2003)",
            &[
                ("Other (2003) - Türkçe Dublaj", 1920),
                ("Other (2003) - Orijinal", 1920),
            ],
        );
        kit.jellyfin
            .watching(vec![version_of(&film, 1, 60)], vec![]);
        let job = kit.job()?;
        let lib = Lib {
            state: &job.state,
            settings: &job.settings,
            user_id: 1,
        };
        let answer = lib
            .watch_now()
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert_eq!(
            shelves(&answer),
            [
                "continue: other-v1 plays other-v1, other-v1=Orijinal other=Türkçe Dublaj",
                "recent: film plays film, film-v1=Türkçe Dublaj film=Orijinal",
                "recent: lone plays lone, one version",
                "recent: show plays show-s1e1, show-s1e1-v1=Türkçe Dublaj show-s1e1=Orijinal",
                "recent-episodes: show-s1e1 plays show-s1e1, show-s1e1-v1=Türkçe Dublaj show-s1e1=Orijinal",
                "forgotten: film plays film, film-v1=Türkçe Dublaj film=Orijinal",
                "forgotten: show plays show-s1e1, show-s1e1-v1=Türkçe Dublaj show-s1e1=Orijinal",
            ],
            "the wanted version first; what Play sends otherwise is as it was"
        );
        let calls = kit.jellyfin.calls();
        let by_id: Vec<&String> = calls.iter().filter(|c| c.contains("?ids=")).collect();
        let asked: Vec<&str> = by_id
            .iter()
            .filter_map(|c| c.split(['=', '&']).nth(1))
            .collect();
        assert_eq!(
            asked,
            ["film,show,show-s1e1", "show-s1e1"],
            "one request per shelf for what its lists lack"
        );
        assert_eq!(
            calls.len(),
            8,
            "4 lists, those 2, and the show's episodes twice: {calls:#?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn the_details_offer_every_version() -> anyhow::Result<()> {
        for (first, film, episode) in [
            (
                None,
                "film=Orijinal film-v1=Türkçe Dublaj",
                "show-s1e1=Orijinal show-s1e1-v1=Türkçe Dublaj",
            ),
            (
                Some(DUB),
                "film-v1=Türkçe Dublaj film=Orijinal",
                "show-s1e1-v1=Türkçe Dublaj show-s1e1=Orijinal",
            ),
        ] {
            let kit = versions_kit("library-details", first).await?;
            let job = kit.job()?;
            let lib = Lib {
                state: &job.state,
                settings: &job.settings,
                user_id: 1,
            };
            let inspect = |id: &'static str| {
                let lib = &lib;
                async move { lib.inspector(id).await.map_err(anyhow::Error::msg) }
            };
            let by_provider = inspect("tmdb-movie-101").await?;
            assert_eq!(by_provider.get("playItemId"), Some(&json!("film")));
            assert_eq!(
                inspect("tmdb-movie-999999").await?.get("code"),
                Some(&json!("not_found"))
            );
            let answer = inspect("film").await?;
            assert_eq!(versions(&answer).as_deref(), Some(film), "{first:?}: film");
            assert_eq!(answer.get("playItemId"), Some(&json!("film")), "as before");
            let answer = inspect("lone").await?;
            assert_eq!(answer.get("versions"), None, "one version: as it was");
            let answer = inspect("show").await?;
            assert_eq!(versions(&answer).as_deref(), Some(episode), "up next");
            let answer = lib
                .season_episodes("show", "show-s1")
                .await
                .map_err(anyhow::Error::msg)?;
            let listed = answer.pointer("/episodes/0").cloned().unwrap_or_default();
            assert_eq!(versions(&listed).as_deref(), Some(episode), "the season");
            assert_eq!(
                listed.get("jellyfinItemId"),
                Some(&json!("show-s1e1")),
                "which is still told apart by its first version"
            );

            // As Continue Watching names a half-watched second version.
            let answer = inspect("film-v1").await?;
            assert_eq!(answer.get("code"), None, "found by its own id");
            assert_eq!(answer.get("jellyfinItemId"), Some(&json!("film-v1")), "it");
            let answer = inspect("gone").await?;
            assert_eq!(answer.get("code"), Some(&json!("not_found")), "gone");
        }
        Ok(())
    }

    #[tokio::test]
    async fn service_requests_stay_off_the_forgotten_shelf() -> anyhow::Result<()> {
        use crate::dbtx::scratch;

        let scratch = scratch::sqlite("library-service").await?;
        let db = &scratch.db;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (1, 'owner@example.test', '', 2)"#,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "jellyfinMediaId") VALUES (1, 'movie', 101, 5, 'a'), (2, 'movie', 102, 5, 'b'), (3, 'movie', 103, 1, NULL)"#,
                r#"INSERT INTO "media_request" ("status", "type", "mediaId", "requestedById", "isServiceRequest", "serverId") VALUES (2, 'movie', 1, 1, false, 0), (2, 'movie', 2, 1, true, 1), (1, 'movie', 3, 1, true, 1)"#,
            ],
        )
        .await?;
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-library-service-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), "{}")?;
        let settings = Settings::from_file_value(json!({}), None)?;
        let lib = Lib {
            state: &AppState::for_tests(db.clone(), &dir)?,
            settings: &settings,
            user_id: 1,
        };
        let shelf = lib
            .forgotten_requests(10)
            .await
            .map_err(anyhow::Error::msg)?;
        assert_eq!(
            shelf.len(),
            1,
            "movie 1; the dub of movie 2 isn't this file"
        );
        assert_eq!(
            db.media_with_active_requests(&[1, 2, 3]).await?,
            [1],
            "nor do service requests hide a title from Discover"
        );
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
