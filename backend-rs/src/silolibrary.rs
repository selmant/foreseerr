//! The Library pages on Silo: the payloads of [`crate::library`], built from
//! the signed-in user's Silo profile instead of a Jellyfin view.
//!
//! Every read goes through Foreseerr's administrator API key as the user's
//! profile (`/admin/users/{account}/profiles/{profile}/catalog…`), which
//! answers with that profile's access, watch state and play targets. So
//! every linked user gets the Library, whether or not Foreseerr keeps a
//! Silo session for them. Only marking watched writes, as the user's own
//! session ([`crate::silosession`]).
//!
//! Ids are Silo content ids (`movie-tmdb-603`, `series-tvdb-81189`,
//! `episode-tvdb-81189-1-2`), in the fields the Jellyfin payloads name
//! `jellyfinItemId` and friends. A season is its number.
//!
//! What Silo's API doesn't give an administrator, and so the Library
//! leaves out on Silo: a resume position in ticks (`startPositionTicks`;
//! the player resumes from Silo's own progress), the last-played date, and
//! a per-title progress percentage on list rows (only an item's own read
//! has one, so it is read for in-progress rows only).

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{json, Map, Value};

use crate::db::Bind;
use crate::jellyfin::{join_all, Job};
use crate::library::{ImageOutcome, Page};
use crate::librarymap::{
    library_item_image_url, num, BrowseQuery, JsObj, MediaInfo, MEDIA_COLUMNS,
};
use crate::settings::Settings;
use crate::silo::{BrowseItem, ItemDetail, Silo, SiloError};
use crate::state::AppState;

/// How many item reads run at once.
const CONCURRENCY: usize = 4;
/// The most episodes of one series read for its seasons.
const MAX_EPISODES: usize = 2000;
/// Artwork URLs remembered per item.
const MAX_ARTWORK: usize = 8192;

/// The artwork URLs a catalog answer gave for one item.
#[derive(Debug, Clone)]
struct Art {
    id: String,
    poster: Option<String>,
    backdrop: Option<String>,
}

impl Art {
    fn url(self, primary: bool) -> Option<String> {
        if primary {
            self.poster
        } else {
            self.backdrop
        }
    }
}

/// Artwork URLs by content id, as catalog answers gave them, so the image
/// route needn't read the item again.
static ARTWORK: Mutex<Vec<Art>> = Mutex::new(Vec::new());

fn remember_artwork(item: &BrowseItem) {
    if item.poster_url.is_none() && item.backdrop_url.is_none() {
        return;
    }
    let mut art = crate::sync::lock(&ARTWORK);
    art.retain(|a| a.id != item.content_id);
    if art.len() >= MAX_ARTWORK {
        art.remove(0);
    }
    art.push(Art {
        id: item.content_id.clone(),
        poster: item.poster_url.clone(),
        backdrop: item.backdrop_url.clone(),
    });
}

fn artwork(id: &str) -> Option<Art> {
    crate::sync::lock(&ARTWORK)
        .iter()
        .find(|a| a.id == id)
        .cloned()
}

/// Whether a path segment can be a Silo content id.
#[must_use]
pub fn is_content_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Why a watched mark wasn't made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkFail {
    /// An answer with this status and `code`.
    Code(u16, &'static str),
    /// Something to log and answer 500 for.
    Internal(String),
}

/// The Library work for one signed-in user on Silo.
#[derive(Debug)]
pub struct SiloLib<'a> {
    /// Shared state (database, outgoing client).
    pub state: &'a AppState,
    /// settings.json as this request sees it.
    pub settings: &'a Settings,
    /// `req.user.id`.
    pub user_id: i64,
}

/// A linked user's account and profile, with the API-key client.
struct Linked {
    server: Silo,
    account: String,
    profile: String,
}

impl Linked {
    async fn query(&self, body: &Value) -> Result<crate::silo::BrowsePage, SiloError> {
        let page = self
            .server
            .profile_query(&self.account, &self.profile, body)
            .await?;
        page.items.iter().for_each(remember_artwork);
        Ok(page)
    }

    async fn query_all(&self, body: &Value, max: usize) -> Result<Vec<BrowseItem>, SiloError> {
        let items = self
            .server
            .profile_query_all(&self.account, &self.profile, body, max)
            .await?;
        items.iter().for_each(remember_artwork);
        Ok(items)
    }

    async fn item(&self, id: &str) -> Result<ItemDetail, SiloError> {
        let detail = self
            .server
            .profile_item(&self.account, &self.profile, id)
            .await?;
        remember_artwork(&detail.item);
        Ok(detail)
    }

    /// Item reads, a few at a time; a title the profile may not see (404)
    /// is left out.
    async fn items(&self, ids: &[String]) -> Result<Vec<ItemDetail>, SiloError> {
        let mut out = Vec::new();
        for chunk in ids.chunks(CONCURRENCY) {
            let jobs: Vec<Job<'_, Result<ItemDetail, SiloError>>> = chunk
                .iter()
                .map(|id| {
                    let job: Job<'_, _> = Box::pin(self.item(id));
                    job
                })
                .collect();
            for result in join_all(jobs).await {
                match result {
                    Ok(detail) => out.push(detail),
                    Err(e) if e.status() == Some(404) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(out)
    }

    /// Every available episode of a series, in season and episode order.
    async fn episodes(&self, series: &ItemDetail) -> Result<Vec<BrowseItem>, SiloError> {
        let body = json!({
            "type": "episode",
            "sort": "title",
            "limit": 100,
            "groups": [{"match": "all", "rules": [
                {"field": "show_title", "op": "is", "value": series.item.title}
            ]}],
        });
        let mut episodes: Vec<BrowseItem> = self
            .query_all(&body, MAX_EPISODES)
            .await?
            .into_iter()
            .filter(|e| e.series_id.as_deref() == Some(series.item.content_id.as_str()))
            .collect();
        episodes.sort_by_key(|e| {
            (
                e.season_number.unwrap_or(i64::MAX),
                e.episode_number.unwrap_or(i64::MAX),
            )
        });
        Ok(episodes)
    }

    /// The ids of a series' episodes in progress.
    async fn episodes_in_progress(&self, series: &ItemDetail) -> Result<Vec<String>, SiloError> {
        let body = json!({
            "type": "episode",
            "limit": 100,
            "groups": [{"match": "all", "rules": [
                {"field": "show_title", "op": "is", "value": series.item.title},
                {"field": "in_progress", "op": "is", "value": true}
            ]}],
        });
        Ok(self
            .query_all(&body, MAX_EPISODES)
            .await?
            .into_iter()
            .filter(|e| e.series_id.as_deref() == Some(series.item.content_id.as_str()))
            .map(|e| e.content_id)
            .collect())
    }
}

/// `S1E2`, when both numbers are there.
fn sxe(item: &BrowseItem) -> Option<String> {
    Some(format!("S{}E{}", item.season_number?, item.episode_number?))
}

/// `S1E2`, else the episode's title.
fn sxe_or_title(item: &BrowseItem) -> String {
    sxe(item).unwrap_or_else(|| {
        if item.title.is_empty() {
            String::from("Episode")
        } else {
            item.title.clone()
        }
    })
}

/// The empty page of a user without a link.
const fn empty(code: &'static str) -> Page {
    Page {
        results: Vec::new(),
        total: 0.0,
        code: Some(code),
    }
}

fn kind_for(media_type: Option<&'static str>) -> &'static str {
    match media_type {
        Some("movie") => "movie",
        Some("tv") => "series",
        _ => "video",
    }
}

/// The `CatalogQuery` of a browse.
fn browse_body(query: &BrowseQuery) -> Value {
    let mut groups: Vec<Value> = Vec::new();
    if let Some(genres) = query.genre.as_ref().filter(|g| !g.is_empty()) {
        let rules: Vec<Value> = genres
            .iter()
            .map(|g| json!({"field": "genre", "op": "is", "value": g}))
            .collect();
        groups.push(json!({"match": "any", "rules": rules}));
    }
    let mut rules: Vec<Value> = Vec::new();
    if let Some(from) = query.year_from {
        rules.push(json!({"field": "year", "op": "gte", "value": from}));
    }
    if let Some(to) = query.year_to {
        rules.push(json!({"field": "year", "op": "lte", "value": to}));
    }
    match query.watched {
        Some("unwatched") => rules.push(json!({"field": "watched", "op": "is", "value": false})),
        Some("played") => rules.push(json!({"field": "watched", "op": "is", "value": true})),
        Some("inProgress") => {
            rules.push(json!({"field": "in_progress", "op": "is", "value": true}));
        }
        _ => {}
    }
    if !rules.is_empty() {
        groups.push(json!({"match": "all", "rules": rules}));
    }
    let sort = match query.sort {
        "title" => "title",
        "premiereDate" => "release_date",
        "lastPlayed" => "date_viewed",
        _ => "added_at",
    };
    let mut body = json!({
        "type": kind_for(query.media_type),
        "sort": sort,
        "order": query.order,
        "limit": query.take,
        "seek": query.skip,
        "groups": groups,
    });
    if let (Some(q), Some(fields)) = (query.q.as_ref(), body.as_object_mut()) {
        fields.insert(String::from("q"), Value::from(q.as_str()));
    }
    body
}

/// What a title needs from the media table.
#[derive(Debug, Default)]
struct MediaRows {
    by_item: HashMap<String, MediaInfo>,
    by_tmdb: Vec<MediaInfo>,
}

impl MediaRows {
    /// The row of an item: by its id or its series' id, else by TMDB id.
    fn of(&self, item: &BrowseItem) -> Option<&MediaInfo> {
        let media_type = if item.kind == "movie" { "movie" } else { "tv" };
        self.by_item
            .get(&item.content_id)
            .or_else(|| item.series_id.as_ref().and_then(|s| self.by_item.get(s)))
            .or_else(|| {
                let tmdb = item.tmdb()?;
                self.by_tmdb
                    .iter()
                    .find(|m| m.tmdb_id == tmdb && m.media_type == media_type)
            })
    }
}

impl SiloLib<'_> {
    /// The user's account and profile, or the code the page shows.
    async fn link(&self) -> Result<Result<Linked, &'static str>, String> {
        let rows = self
            .state
            .db
            .rows(
                r#"SELECT "siloUserId", "siloProfileId" FROM "user" WHERE "id" = ?1"#,
                &[Bind::Int(self.user_id)],
            )
            .await
            .map_err(|e| format!("loading the Silo link failed: {e:#}"))?;
        let text = |key: &str| {
            rows.first()
                .and_then(|r| r.get(key))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let (Some(account), Some(profile)) = (text("siloUserId"), text("siloProfileId")) else {
            return Ok(Err("not_linked"));
        };
        Ok(Ok(Linked {
            server: Silo::from_settings(self.state.outbound.clone(), self.settings),
            account,
            profile,
        }))
    }

    /// The media rows of `items` (and their series).
    async fn media_rows(&self, items: &[&BrowseItem]) -> Result<MediaRows, String> {
        let mut ids: Vec<String> = Vec::new();
        for item in items {
            for id in [Some(&item.content_id), item.series_id.as_ref()]
                .into_iter()
                .flatten()
            {
                if !id.is_empty() && !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
        }
        let mut rows = MediaRows::default();
        if !ids.is_empty() {
            let placeholders = (1..=ids.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                r#"SELECT {MEDIA_COLUMNS} FROM "media" m WHERE m."jellyfinMediaId" IN ({placeholders}) OR m."jellyfinMediaId4k" IN ({placeholders}) ORDER BY m."id" ASC"#
            );
            let binds: Vec<Bind> = ids.iter().map(|id| Bind::Text(id.clone())).collect();
            for row in &self
                .state
                .db
                .rows(&sql, &binds)
                .await
                .map_err(|e| format!("loading media by Silo id failed: {e:#}"))?
            {
                let media = MediaInfo::from_row(row, self.settings)?;
                for key in [&media.jellyfin_media_id, &media.jellyfin_media_id4k]
                    .into_iter()
                    .flatten()
                    .filter(|k| !k.is_empty())
                {
                    rows.by_item.insert(key.clone(), media.clone());
                }
            }
        }
        let mut tmdb_ids: Vec<i64> = Vec::new();
        for item in items {
            if rows.of(item).is_none() {
                if let Some(id) = item.tmdb().filter(|id| !tmdb_ids.contains(id)) {
                    tmdb_ids.push(id);
                }
            }
        }
        if !tmdb_ids.is_empty() {
            let list = tmdb_ids
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                r#"SELECT {MEDIA_COLUMNS} FROM "media" m WHERE m."tmdbId" IN ({list}) ORDER BY m."id" ASC"#
            );
            for row in &self
                .state
                .db
                .rows(&sql, &[])
                .await
                .map_err(|e| format!("loading related media failed: {e:#}"))?
            {
                rows.by_tmdb.push(MediaInfo::from_row(row, self.settings)?);
            }
        }
        Ok(rows)
    }

    /// One `LibraryTitle` (`mapJellyfinItemsToLibraryTitles` for Silo).
    fn title(&self, item: &BrowseItem, media: Option<&MediaInfo>, progress: Option<f64>) -> JsObj {
        let episode = item.kind == "episode";
        let series = item.kind == "series";
        let movie = item.kind == "movie";
        let media_type = match media.map(|m| m.media_type.as_str()) {
            Some("movie") => "movie",
            Some("tv") => "tv",
            _ if movie => "movie",
            _ => "tv",
        };
        let series_id = if series {
            Some(item.content_id.as_str())
        } else if episode {
            item.series_id.as_deref()
        } else {
            None
        };
        let play_item = if series {
            item.play_content_id.as_deref()
        } else {
            Some(item.content_id.as_str())
        };
        let host = crate::silo::web_host(self.settings);
        let media_url = media
            .and_then(|m| m.media_url.clone())
            .unwrap_or_else(|| crate::silo::item_url(&host, &item.content_id));
        let title = if episode {
            item.series_title
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| item.title.clone())
        } else {
            item.title.clone()
        };
        let subtitle = episode.then(|| match (sxe(item), item.series_title.as_deref()) {
            (Some(code), Some(name)) if !name.is_empty() => format!("{code} · {name}"),
            (Some(code), _) => code,
            (None, name) => name.unwrap_or_default().to_owned(),
        });
        let poster_item = if episode {
            item.series_id.as_deref().unwrap_or(&item.content_id)
        } else {
            &item.content_id
        };
        let in_progress = !series && !item.user_state.played && progress.is_some();
        let mut out = JsObj::default();
        out.set("mediaId", media.map(|m| Value::from(m.id)));
        out.set(
            "tmdbId",
            media
                .map(|m| m.tmdb_id)
                .or_else(|| item.tmdb())
                .map(Value::from),
        );
        out.put("mediaType", Value::from(media_type));
        out.put("jellyfinItemId", Value::from(item.content_id.as_str()));
        out.set("playItemId", play_item.map(Value::from));
        out.set("jellyfinSeriesId", series_id.map(Value::from));
        out.put("title", Value::from(title));
        out.set("subtitle", subtitle.map(Value::from));
        out.set(
            "overview",
            item.overview
                .clone()
                .filter(|o| !o.is_empty())
                .map(Value::from),
        );
        out.put("mediaUrl", Value::from(media_url));
        out.set("status", media.map(|m| Value::from(m.status)));
        out.set("progressPercent", progress.map(num));
        out.set("year", item.year.map(Value::from));
        out.set(
            "genres",
            (!item.genres.is_empty()).then(|| json!(item.genres)),
        );
        out.put("watched", Value::Bool(item.user_state.played));
        out.put("inProgress", Value::Bool(in_progress));
        out.set("addedAt", item.added_at.clone().map(Value::from));
        out.put(
            "posterUrl",
            Value::from(library_item_image_url(poster_item, "primary")),
        );
        out.set(
            "backdropUrl",
            item.backdrop_url
                .as_ref()
                .map(|_| Value::from(library_item_image_url(&item.content_id, "backdrop"))),
        );
        out.set(
            "runtimeMinutes",
            item.runtime.filter(|r| *r > 0).map(Value::from),
        );
        out.put("inspectorItemId", Value::from(poster_item));
        if series {
            if let Some(unplayed) = item.user_state.unplayed_count {
                out.put("unplayedItemCount", Value::from(unplayed));
                let watched = item.user_state.watched_count.unwrap_or(0);
                out.put("availableEpisodeCount", Value::from(unplayed + watched));
            }
        }
        out
    }

    /// Titles for `items`, with their media rows; `progress` by content id.
    async fn titles(
        &self,
        items: &[&BrowseItem],
        progress: &HashMap<String, f64>,
    ) -> Result<Vec<JsObj>, String> {
        let rows = self.media_rows(items).await?;
        Ok(items
            .iter()
            .map(|item| self.title(item, rows.of(item), progress.get(&item.content_id).copied()))
            .collect())
    }

    /// `GET /library/watch-now`.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub async fn watch_now(&self) -> Result<Value, String> {
        let linked = match self.link().await? {
            Ok(linked) => linked,
            Err(code) => return Ok(json!({"shelves": [], "code": code})),
        };
        let in_progress = |kind: &str| {
            json!({"type": kind, "sort": "date_viewed", "order": "desc", "limit": 16,
                "groups": [{"match": "all", "rules": [{"field": "in_progress", "op": "is", "value": true}]}]})
        };
        let queries = [
            in_progress("movie"),
            in_progress("episode"),
            json!({"type": "video", "sort": "date_viewed", "order": "desc", "limit": 50}),
            json!({"type": "video", "sort": "added_at", "order": "desc", "limit": 16}),
            json!({"type": "episode", "sort": "added_at", "order": "desc", "limit": 48}),
        ];
        let [q_movies, q_episodes, q_viewed, q_recent, q_recent_episodes] = &queries;
        let (movies, episodes, viewed, recent, recent_episodes) = tokio::join!(
            linked.query(q_movies),
            linked.query(q_episodes),
            linked.query(q_viewed),
            linked.query(q_recent),
            linked.query(q_recent_episodes),
        );
        let mut failures = Vec::new();
        let mut ok = |result: Result<crate::silo::BrowsePage, SiloError>| match result {
            Ok(page) => page.items,
            Err(e) => {
                failures.push(e.to_string());
                Vec::new()
            }
        };
        let (movies, episodes, viewed, recent, recent_episodes) = (
            ok(movies),
            ok(episodes),
            ok(viewed),
            ok(recent),
            ok(recent_episodes),
        );
        if !failures.is_empty() {
            tracing::error!(
                "Failed to load some Silo watch-now sources: {}",
                failures.join("; ")
            );
        }
        // Continue Watching: movies and episodes in progress, most recently
        // watched first (by the title, or the episode's series).
        let rank = |item: &BrowseItem| {
            let key = item.series_id.as_deref().unwrap_or(&item.content_id);
            viewed
                .iter()
                .position(|v| v.content_id == key)
                .unwrap_or(usize::MAX)
        };
        let mut resumable: Vec<BrowseItem> = movies.into_iter().chain(episodes).collect();
        resumable.sort_by_key(rank);
        resumable.truncate(16);
        let ids: Vec<String> = resumable.iter().map(|i| i.content_id.clone()).collect();
        let progress: HashMap<String, f64> = match linked.items(&ids).await {
            Ok(details) => details
                .iter()
                .filter_map(|d| {
                    let pct = d.user_data.as_ref()?.progress_percent()?;
                    Some((d.item.content_id.clone(), pct))
                })
                .collect(),
            Err(e) => {
                tracing::debug!("Failed to read Silo progress: {e}");
                HashMap::new()
            }
        };
        let refs: Vec<&BrowseItem> = resumable.iter().collect();
        let continuing = self.titles(&refs, &progress).await?;
        // Recently Added, playable only (a series needs a next episode).
        let refs: Vec<&BrowseItem> = recent
            .iter()
            .filter(|i| i.kind != "series" || i.play_content_id.is_some())
            .collect();
        let recent = self.titles(&refs, &HashMap::new()).await?;
        // Recently Added Episodes: the newest per series.
        let mut seen: Vec<&str> = Vec::new();
        let refs: Vec<&BrowseItem> = recent_episodes
            .iter()
            .filter(|e| {
                let key = e.series_id.as_deref().unwrap_or(&e.content_id);
                if seen.contains(&key) {
                    false
                } else {
                    seen.push(key);
                    true
                }
            })
            .take(16)
            .collect();
        let recent_episodes = self.titles(&refs, &HashMap::new()).await?;
        let forgotten = self.ready_to_watch(&linked, 16).await?;
        let shelves: Vec<Value> = [
            ("continue", "Continue Watching", continuing),
            ("recent", "Recently Added", recent),
            ("recent-episodes", "Recently Added Episodes", recent_episodes),
            ("forgotten", "Ready to Watch", forgotten),
        ]
        .into_iter()
        .filter(|(_, _, items)| !items.is_empty())
        .map(|(id, title, items)| {
            json!({"id": id, "title": title, "items": items.iter().map(JsObj::to_value).collect::<Vec<_>>()})
        })
        .collect();
        if shelves.is_empty() && !failures.is_empty() {
            return Ok(json!({"shelves": [], "code": "server_unreachable"}));
        }
        Ok(json!({ "shelves": shelves }))
    }

    /// Ready to Watch: the user's available requests Silo can play.
    async fn ready_to_watch(&self, linked: &Linked, limit: usize) -> Result<Vec<JsObj>, String> {
        let sql = format!(
            r#"SELECT r."is4k" AS "is4k", {MEDIA_COLUMNS} FROM "media_request" r LEFT JOIN "media" m ON m."id" = r."mediaId" WHERE r."requestedById" = ?1 AND r."status" IN (2, 5) AND m."status" IN (5, 4) AND (m."jellyfinMediaId" IS NOT NULL OR m."jellyfinMediaId4k" IS NOT NULL) ORDER BY r."updatedAt" DESC, r."id" ASC LIMIT {}"#,
            limit * 2
        );
        let rows = self
            .state
            .db
            .rows(&sql, &[Bind::Int(self.user_id)])
            .await
            .map_err(|e| format!("loading forgotten requests failed: {e:#}"))?;
        let mut ids: Vec<String> = Vec::new();
        for row in &rows {
            let media = MediaInfo::from_row(row, self.settings)?;
            let four_k = matches!(row.get("is4k"), Some(Value::Bool(true)))
                || row
                    .get("is4k")
                    .and_then(Value::as_i64)
                    .is_some_and(|n| n != 0);
            let preferred = if four_k {
                &media.jellyfin_media_id4k
            } else {
                &media.jellyfin_media_id
            };
            if let Some(id) = preferred
                .clone()
                .or(media.jellyfin_media_id)
                .or(media.jellyfin_media_id4k)
                .filter(|id| is_content_id(id) && !ids.contains(id))
            {
                ids.push(id);
            }
            if ids.len() >= limit {
                break;
            }
        }
        let details = match linked.items(&ids).await {
            Ok(details) => details,
            Err(e) => {
                tracing::debug!("Failed to read Ready to Watch titles from Silo: {e}");
                return Ok(Vec::new());
            }
        };
        let playable: Vec<&BrowseItem> = details
            .iter()
            .map(|d| &d.item)
            .filter(|i| i.kind != "series" || i.play_content_id.is_some())
            .collect();
        self.titles(&playable, &HashMap::new()).await
    }

    /// `GET /library/available` and `/library/search`.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub async fn available(
        &self,
        take: i64,
        skip: i64,
        media_type: Option<&'static str>,
        query: Option<&str>,
    ) -> Result<Page, String> {
        let linked = match self.link().await? {
            Ok(linked) => linked,
            Err(code) => return Ok(empty(code)),
        };
        let query = query.map(str::trim).filter(|q| !q.is_empty());
        let numeric = query.filter(|q| q.bytes().all(|b| b.is_ascii_digit()));
        if let (Some(q), None) = (query, numeric) {
            let body = json!({"type": kind_for(media_type), "q": q, "limit": take, "seek": skip});
            return match linked.query(&body).await {
                Ok(page) => {
                    let refs: Vec<&BrowseItem> = page
                        .items
                        .iter()
                        .filter(|i| i.kind != "series" || i.play_content_id.is_some())
                        .collect();
                    let titles = self.titles(&refs, &HashMap::new()).await?;
                    Ok(Page {
                        total: crate::jsnum::from_i64(
                            i64::try_from(titles.len()).unwrap_or(i64::MAX),
                        ),
                        results: titles.iter().map(JsObj::to_value).collect(),
                        code: None,
                    })
                }
                Err(e) => {
                    tracing::error!("Failed to search the Silo library: {e}");
                    Ok(empty("server_unreachable"))
                }
            };
        }
        let mut filter = String::from(
            r#"m."status" IN (5, 4) AND (m."jellyfinMediaId" IS NOT NULL OR m."jellyfinMediaId4k" IS NOT NULL)"#,
        );
        let mut binds = Vec::new();
        if let Some(media_type) = media_type {
            binds.push(Bind::Text(media_type.to_owned()));
            filter = format!(r#"{filter} AND m."mediaType" = ?{}"#, binds.len());
        }
        if let Some(q) = numeric {
            let tmdb_id = q
                .parse::<i64>()
                .map_err(|_| String::from("a numeric q beyond safe integers"))?;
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
                    r#"SELECT {MEDIA_COLUMNS} FROM "media" m WHERE {filter} ORDER BY m."mediaAddedAt" DESC NULLS LAST, m."updatedAt" DESC LIMIT {take} OFFSET {skip}"#
                ),
                &binds,
            )
            .await
            .map_err(|e| format!("listing available media failed: {e:#}"))?;
        let mut ids = Vec::new();
        for row in &rows {
            let media = MediaInfo::from_row(row, self.settings)?;
            if let Some(id) = media
                .jellyfin_media_id
                .or(media.jellyfin_media_id4k)
                .filter(|id| is_content_id(id))
            {
                ids.push(id);
            }
        }
        let details = match linked.items(&ids).await {
            Ok(details) => details,
            Err(e) => {
                tracing::error!("Failed to read available titles from Silo: {e}");
                return Ok(empty("server_unreachable"));
            }
        };
        let refs: Vec<&BrowseItem> = details
            .iter()
            .map(|d| &d.item)
            .filter(|i| i.kind != "series" || i.play_content_id.is_some())
            .collect();
        let titles = self.titles(&refs, &HashMap::new()).await?;
        Ok(Page {
            results: titles.iter().map(JsObj::to_value).collect(),
            total: crate::jsnum::from_i64(total),
            code: None,
        })
    }

    /// `GET /library/browse`.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub async fn browse(&self, query: &BrowseQuery) -> Result<Page, String> {
        let linked = match self.link().await? {
            Ok(linked) => linked,
            Err(code) => return Ok(empty(code)),
        };
        match linked.query(&browse_body(query)).await {
            Ok(page) => {
                let refs: Vec<&BrowseItem> = page.items.iter().collect();
                let titles = self.titles(&refs, &HashMap::new()).await?;
                let total = page
                    .total
                    .unwrap_or_else(|| i64::try_from(titles.len()).unwrap_or(0) + query.skip);
                Ok(Page {
                    results: titles.iter().map(JsObj::to_value).collect(),
                    total: crate::jsnum::from_i64(total),
                    code: None,
                })
            }
            Err(e) => {
                tracing::error!("Failed to browse the Silo library: {e}");
                Ok(empty("server_unreachable"))
            }
        }
    }

    /// `GET /library/facets`: genres, and the year range from the oldest
    /// and newest title.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub async fn facets(&self, media_type: Option<&'static str>) -> Result<Value, String> {
        let linked = match self.link().await? {
            Ok(linked) => linked,
            Err(code) => return Ok(json!({"genres": [], "code": code})),
        };
        let kind = kind_for(media_type);
        let year = |order: &str| json!({"type": kind, "sort": "year", "order": order, "limit": 1});
        let (asc, desc) = (year("asc"), year("desc"));
        let (filters, oldest, newest) = tokio::join!(
            linked
                .server
                .profile_filters(&linked.account, &linked.profile, kind),
            linked.query(&asc),
            linked.query(&desc),
        );
        let filters = match filters {
            Ok(filters) => filters,
            Err(e) => {
                tracing::error!("Failed to load Silo library facets: {e}");
                return Ok(json!({"genres": [], "code": "server_unreachable"}));
            }
        };
        let first_year =
            |page: Result<crate::silo::BrowsePage, SiloError>| page.ok()?.items.first()?.year;
        let mut out = Map::new();
        out.insert(String::from("genres"), json!(filters.genres));
        if let Some(min) = first_year(oldest) {
            out.insert(String::from("yearMin"), Value::from(min));
        }
        if let Some(max) = first_year(newest) {
            out.insert(String::from("yearMax"), Value::from(max));
        }
        Ok(Value::Object(out))
    }

    /// `GET /library/items/{id}`: a movie, or a series (an episode resolves
    /// to its series).
    ///
    /// # Errors
    ///
    /// Database errors.
    pub async fn inspector(&self, item_id: &str) -> Result<Value, String> {
        let stub = |id: &str, media_type: &str, title: &str, code: &str| json!({"jellyfinItemId": id, "mediaType": media_type, "title": title, "code": code});
        let linked = match self.link().await? {
            Ok(linked) => linked,
            Err(code) => return Ok(stub(item_id, "movie", "Title", code)),
        };
        let item = match linked.item(item_id).await {
            Ok(item) => item,
            Err(e) if e.status() == Some(404) => {
                return Ok(stub(item_id, "movie", "Title", "not_found"))
            }
            Err(e) => {
                tracing::error!("Failed to load Silo library item {item_id}: {e}");
                return Ok(stub(item_id, "movie", "Title", "server_unreachable"));
            }
        };
        let target = match item
            .item
            .series_id
            .clone()
            .filter(|_| item.item.kind == "episode")
        {
            Some(series) => match linked.item(&series).await {
                Ok(series) => series,
                Err(e) if e.status() == Some(404) => {
                    return Ok(stub(&series, "tv", "Series", "not_found"))
                }
                Err(e) => {
                    tracing::error!("Failed to load Silo series {series}: {e}");
                    return Ok(stub(&series, "tv", "Series", "server_unreachable"));
                }
            },
            None => item,
        };
        let progress: HashMap<String, f64> = target
            .user_data
            .as_ref()
            .and_then(crate::silo::UserData::progress_percent)
            .map(|pct| (target.item.content_id.clone(), pct))
            .into_iter()
            .collect();
        let titles = self.titles(&[&target.item], &progress).await?;
        let title = titles.into_iter().next().unwrap_or_default();
        if target.item.kind != "series" {
            let play_url = title.get("mediaUrl").cloned();
            return Ok(inspector_response(&title, play_url, None));
        }
        let detail = self.series_with(&linked, &target).await?;
        Ok(inspector_response(
            &title,
            detail.get("playUrl").cloned(),
            Some(&detail),
        ))
    }

    /// `GET /library/series/{id}`.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub async fn series_detail(&self, series_id: &str) -> Result<Value, String> {
        let stub = |code: &str| json!({"jellyfinSeriesId": series_id, "title": "Series", "seasons": [], "code": code});
        let linked = match self.link().await? {
            Ok(linked) => linked,
            Err(code) => return Ok(stub(code)),
        };
        let series = match linked.item(series_id).await {
            Ok(series) if series.item.kind == "series" => series,
            Ok(_) => return Ok(stub("not_found")),
            Err(e) if e.status() == Some(404) => return Ok(stub("not_found")),
            Err(e) => {
                tracing::error!("Failed to load Silo series {series_id}: {e}");
                return Ok(stub("server_unreachable"));
            }
        };
        Ok(self.series_with(&linked, &series).await?.to_value())
    }

    /// The series panel: seasons with episodes on Silo, and what Play
    /// starts (Silo's own pick for the profile).
    async fn series_with(&self, linked: &Linked, series: &ItemDetail) -> Result<JsObj, String> {
        let id = series.item.content_id.as_str();
        let mut out = JsObj::default();
        out.put("jellyfinSeriesId", Value::from(id));
        let episodes = match linked.episodes(series).await {
            Ok(episodes) => episodes,
            Err(e) => {
                tracing::error!("Failed to load Silo episodes of {id}: {e}");
                out.put("title", Value::from(series.item.title.as_str()));
                out.put("seasons", json!([]));
                out.put("code", Value::from("server_unreachable"));
                return Ok(out);
            }
        };
        let rows = self.media_rows(&[&series.item]).await?;
        let mut seasons: Vec<i64> = episodes.iter().filter_map(|e| e.season_number).collect();
        seasons.dedup();
        let seasons: Vec<Value> = seasons
            .into_iter()
            .map(|n| {
                let count = episodes
                    .iter()
                    .filter(|e| e.season_number == Some(n))
                    .count();
                json!({
                    "jellyfinSeasonId": n.to_string(),
                    "name": if n == 0 { String::from("Specials") } else { format!("Season {n}") },
                    "indexNumber": n,
                    "episodeCount": count,
                })
            })
            .collect();
        let target = series
            .item
            .play_content_id
            .as_deref()
            .and_then(|play| episodes.iter().find(|e| e.content_id == play));
        let all_watched = !episodes.is_empty() && episodes.iter().all(|e| e.user_state.played);
        out.set(
            "tmdbId",
            rows.of(&series.item)
                .map(|m| m.tmdb_id)
                .or_else(|| series.item.tmdb())
                .map(Value::from),
        );
        out.put("title", Value::from(series.item.title.as_str()));
        if let Some(target) = target {
            let host = crate::silo::web_host(self.settings);
            let verb = if all_watched { "Rewatch" } else { "Up next" };
            out.put("playItemId", Value::from(target.content_id.as_str()));
            out.put(
                "playUrl",
                Value::from(crate::silo::item_url(&host, &target.content_id)),
            );
            out.put(
                "subtitle",
                Value::from(format!("{verb} {}", sxe_or_title(target))),
            );
        }
        out.put("seasons", Value::Array(seasons));
        Ok(out)
    }

    /// `GET /library/series/{id}/seasons/{season}/episodes`, `season` being
    /// the season number.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub async fn season_episodes(&self, series_id: &str, season: &str) -> Result<Value, String> {
        let stub = |code: &str| json!({"jellyfinSeriesId": series_id, "jellyfinSeasonId": season, "episodes": [], "code": code});
        let Ok(number) = season.parse::<i64>() else {
            return Ok(stub("not_found"));
        };
        let linked = match self.link().await? {
            Ok(linked) => linked,
            Err(code) => return Ok(stub(code)),
        };
        let series = match linked.item(series_id).await {
            Ok(series) if series.item.kind == "series" => series,
            Ok(_) => return Ok(stub("not_found")),
            Err(e) if e.status() == Some(404) => return Ok(stub("not_found")),
            Err(e) => {
                tracing::error!("Failed to load Silo series {series_id}: {e}");
                return Ok(stub("server_unreachable"));
            }
        };
        let (episodes, in_progress) = tokio::join!(
            linked.episodes(&series),
            linked.episodes_in_progress(&series)
        );
        let episodes = match episodes {
            Ok(episodes) => episodes,
            Err(e) => {
                tracing::error!("Failed to load Silo season {series_id}/{season}: {e}");
                return Ok(stub("server_unreachable"));
            }
        };
        let in_season: Vec<&BrowseItem> = episodes
            .iter()
            .filter(|e| e.season_number == Some(number))
            .collect();
        let started: Vec<String> = in_progress
            .unwrap_or_default()
            .into_iter()
            .filter(|id| in_season.iter().any(|e| e.content_id == *id))
            .collect();
        let progress: HashMap<String, f64> = linked
            .items(&started)
            .await
            .unwrap_or_default()
            .iter()
            .filter_map(|d| {
                Some((
                    d.item.content_id.clone(),
                    d.user_data.as_ref()?.progress_percent()?,
                ))
            })
            .collect();
        let host = crate::silo::web_host(self.settings);
        let list: Vec<Value> = in_season
            .iter()
            .map(|e| {
                let mut out = JsObj::default();
                out.put("jellyfinItemId", Value::from(e.content_id.as_str()));
                out.put(
                    "name",
                    Value::from(if e.title.is_empty() {
                        "Episode"
                    } else {
                        &e.title
                    }),
                );
                out.set("indexNumber", e.episode_number.map(Value::from));
                out.set("parentIndexNumber", e.season_number.map(Value::from));
                out.set("subtitle", sxe(e).map(Value::from));
                out.set(
                    "overview",
                    e.overview
                        .clone()
                        .filter(|o| !o.is_empty())
                        .map(Value::from),
                );
                out.put(
                    "mediaUrl",
                    Value::from(crate::silo::item_url(&host, &e.content_id)),
                );
                out.set(
                    "progressPercent",
                    progress.get(&e.content_id).copied().map(num),
                );
                out.put("watched", Value::Bool(e.user_state.played));
                out.to_value()
            })
            .collect();
        let can_mark = crate::silosession::is_kept(self.state, self.user_id)
            .await
            .unwrap_or(false);
        Ok(json!({
            "jellyfinSeriesId": series_id,
            "jellyfinSeasonId": season,
            "episodes": list,
            "canMarkWatched": can_mark,
        }))
    }

    /// `GET /library/items/{id}/images/{type}`.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub async fn image(&self, item_id: &str, primary: bool) -> Result<ImageOutcome, String> {
        if let Some((bytes, content_type)) =
            crate::libraryimagecache::get(self.user_id, item_id, primary)
        {
            return Ok(ImageOutcome::Image(bytes, content_type));
        }
        let linked = match self.link().await? {
            Ok(linked) => linked,
            Err(code) => return Ok(ImageOutcome::Error(401, code)),
        };
        let url = match artwork(item_id) {
            Some(art) => art.url(primary),
            None => match linked.item(item_id).await {
                Ok(detail) => {
                    if primary {
                        detail.item.poster_url
                    } else {
                        detail.item.backdrop_url
                    }
                }
                Err(e) if e.status() == Some(404) => {
                    return Ok(ImageOutcome::Error(404, "not_found"))
                }
                Err(e) => {
                    tracing::error!("Failed to read Silo artwork of {item_id}: {e}");
                    return Ok(ImageOutcome::Error(502, "Failed to load image"));
                }
            },
        };
        let Some(url) = url else {
            return Ok(ImageOutcome::Error(404, "not_found"));
        };
        match linked.server.artwork(&url).await {
            Ok((bytes, content_type)) => {
                crate::libraryimagecache::set(
                    self.user_id,
                    item_id,
                    primary,
                    bytes.clone(),
                    &content_type,
                );
                Ok(ImageOutcome::Image(bytes, content_type))
            }
            Err(e) if e.status() == Some(404) => Ok(ImageOutcome::Error(404, "not_found")),
            Err(e) => {
                tracing::error!("Failed to proxy Silo artwork of {item_id}: {e}");
                Ok(ImageOutcome::Error(502, "Failed to load image"))
            }
        }
    }

    /// `POST`/`DELETE /library/items/{id}/watched`: marks a title (a series
    /// or season: every episode) watched or not, as the user's profile,
    /// with the user's own Silo session.
    ///
    /// # Errors
    ///
    /// [`MarkFail`] with the code to answer.
    pub async fn set_watched(&self, item_id: &str, watched: bool) -> Result<(), MarkFail> {
        use crate::silosession::SessionError;
        let linked = match self.link().await.map_err(MarkFail::Internal)? {
            Ok(linked) => linked,
            Err(code) => return Err(MarkFail::Code(409, code)),
        };
        for attempt in 0..2 {
            let session =
                match crate::silosession::client(self.state, self.settings, self.user_id).await {
                    Ok((session, account)) if account == linked.account => session,
                    Ok(_) | Err(SessionError::SignInRequired) => {
                        return Err(MarkFail::Code(409, "silo_sign_in_required"))
                    }
                    Err(SessionError::Unavailable(why)) => {
                        tracing::warn!("Renewing the Silo session failed: {why}");
                        return Err(MarkFail::Code(503, "server_unreachable"));
                    }
                    Err(SessionError::Internal(why)) => return Err(MarkFail::Internal(why)),
                };
            match session
                .with_profile(&linked.profile)
                .set_watched(item_id, watched)
                .await
            {
                Ok(()) => return Ok(()),
                Err(e) if e.status() == Some(401) && attempt == 0 => {
                    crate::silosession::refused(self.user_id);
                }
                Err(e) => {
                    tracing::warn!("Marking {item_id} on Silo failed: {e}");
                    return Err(match (e.status(), e.code()) {
                        (Some(403), Some("profile_verification_required")) => {
                            MarkFail::Code(409, "profile_pin_required")
                        }
                        (Some(401 | 403), _) => MarkFail::Code(409, "silo_sign_in_required"),
                        (Some(404), _) => MarkFail::Code(404, "not_found"),
                        _ => MarkFail::Code(503, "server_unreachable"),
                    });
                }
            }
        }
        Err(MarkFail::Code(409, "silo_sign_in_required"))
    }
}

/// `toInspectorResponse` for Silo: the title, the play link and the series
/// panel's extras.
fn inspector_response(title: &JsObj, play_url: Option<Value>, series: Option<&JsObj>) -> Value {
    let field = |key: &str| title.get(key).cloned();
    let extra = |key: &str| series.and_then(|s| s.get(key).cloned());
    let mut out = JsObj::default();
    out.set("jellyfinItemId", field("jellyfinItemId"));
    out.set("jellyfinSeriesId", field("jellyfinSeriesId"));
    out.set("mediaType", field("mediaType"));
    out.set("title", field("title"));
    out.set("subtitle", extra("subtitle").or_else(|| field("subtitle")));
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
        "playItemId",
        if series.is_some() {
            extra("playItemId")
        } else {
            field("playItemId")
        },
    );
    out.set("playUrl", play_url);
    for key in ["mediaUrl", "mediaId", "tmdbId", "status"] {
        out.set(key, field(key));
    }
    out.set("seasons", extra("seasons"));
    out.set("code", extra("code"));
    out.to_value()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Result<crate::silo::BrowsePage, serde_json::Error> {
        serde_json::from_str(&crate::silo::tests::fixture(name))
    }

    #[test]
    fn content_ids() {
        for id in [
            "movie-tmdb-603",
            "series-tvdb-81189",
            "local-6f719db26f77b4b984b30fa66b38",
        ] {
            assert!(is_content_id(id), "{id}");
        }
        for id in ["", "a/b", "a b", "../x"] {
            assert!(!is_content_id(id), "{id:?}");
        }
    }

    #[test]
    fn browse_queries() {
        let query = BrowseQuery {
            q: Some(String::from("bad")),
            media_type: Some("tv"),
            watched: Some("inProgress"),
            genre: Some(vec![String::from("Drama"), String::from("Crime")]),
            year_from: Some(2000),
            year_to: None,
            sort: "lastPlayed",
            order: "desc",
            take: 24,
            skip: 48,
        };
        assert_eq!(
            browse_body(&query),
            json!({
                "type": "series", "sort": "date_viewed", "order": "desc", "limit": 24, "seek": 48, "q": "bad",
                "groups": [
                    {"match": "any", "rules": [
                        {"field": "genre", "op": "is", "value": "Drama"},
                        {"field": "genre", "op": "is", "value": "Crime"}
                    ]},
                    {"match": "all", "rules": [
                        {"field": "year", "op": "gte", "value": 2000},
                        {"field": "in_progress", "op": "is", "value": true}
                    ]}
                ]
            }),
            "every filter maps onto a catalog rule"
        );
        assert_eq!(kind_for(Some("movie")), "movie");
        assert_eq!(kind_for(None), "video");
    }

    #[test]
    fn reads_profile_pages() -> Result<(), serde_json::Error> {
        let page = fixture("profile_catalog_query")?;
        let series = page.items.iter().find(|i| i.kind == "series").map(|s| {
            (
                s.play_content_id.as_deref(),
                s.tmdb(),
                s.user_state.unplayed_count,
            )
        });
        assert_eq!(
            series,
            Some((Some("episode-tvdb-81189-1-2"), Some(1396), Some(2))),
            "a series carries the profile's next episode"
        );
        let episodes = fixture("profile_catalog_episodes")?;
        let first = episodes.items.iter().find(|e| e.episode_number == Some(1));
        assert_eq!(
            first.map(|e| (e.series_id.as_deref(), e.user_state.played, e.tmdb())),
            Some((Some("series-tvdb-81189"), true, None)),
            "an episode's own TMDB id isn't the series'"
        );
        let detail: ItemDetail =
            serde_json::from_str(&crate::silo::tests::fixture("profile_catalog_item_movie"))?;
        assert_eq!(
            detail
                .user_data
                .as_ref()
                .and_then(crate::silo::UserData::progress_percent),
            Some(40.0),
            "12 of 30 seconds"
        );
        let filters: crate::silo::Filters =
            serde_json::from_str(&crate::silo::tests::fixture("profile_catalog_filters"))?;
        assert_eq!(filters.genres.len(), 6, "the profile's genres");
        assert!(filters.genres.iter().any(|g| g == "Science Fiction"));
        Ok(())
    }
}
