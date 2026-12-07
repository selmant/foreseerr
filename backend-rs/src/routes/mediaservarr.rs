//! `server/routes/mediaServarr.ts`, first half.
//!
//! The Radarr/Sonarr context of a mapped media item and the interactive
//! release search and grab. The manual import routes are in
//! `mediaimports`; both share the helpers here.
//!
//! Errors follow `routeError`: an error thrown with a status keeps it, an
//! Arr error answer passes its status and message through, anything else
//! is a 502. Before any token is issued or redeemed, a request whose Arr
//! call got no answer at all is handed to Node, so the message is Node's
//! own; later failures carry the closest message reqwest gives.

use std::future::Future;
use std::pin::Pin;

use axum::http::Method;
use serde_json::{Map, Value};

use super::arrcall::{ArrError, ArrServer};
use super::mediawrite::{load_media, timeout_ms, MANAGE_REQUESTS};
use super::servarrtokens::{self, Token};
use super::{Outcome, Ready, Table};
use crate::settings::public::truthy;

pub(super) type Native<'a> = Pin<Box<dyn Future<Output = Outcome> + Send + 'a>>;

/// This module's and `mediaimports`'s routes.
pub(super) const ROUTES: &Table = &[
    ("/api/v1/media/{id}/servarr/context", Method::GET, context),
    ("/api/v1/media/{id}/servarr/releases", Method::GET, releases),
    ("/api/v1/media/{id}/servarr/releases", Method::POST, grab),
    (
        "/api/v1/media/{id}/servarr/imports/sources",
        Method::GET,
        super::mediaimports::sources,
    ),
    (
        "/api/v1/media/{id}/servarr/imports/scan",
        Method::POST,
        super::mediaimports::scan,
    ),
    (
        "/api/v1/media/{id}/servarr/imports/options",
        Method::GET,
        super::mediaimports::options,
    ),
    (
        "/api/v1/media/{id}/servarr/imports/reprocess",
        Method::POST,
        super::mediaimports::reprocess,
    ),
    (
        "/api/v1/media/{id}/servarr/imports",
        Method::GET,
        super::mediaimports::list,
    ),
    (
        "/api/v1/media/{id}/servarr/imports",
        Method::POST,
        super::mediaimports::import,
    ),
    (
        "/api/v1/media/{id}/servarr/commands/{token}",
        Method::GET,
        super::mediaimports::command,
    ),
];

/// Why a route stops.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Fail {
    /// An error thrown with a status.
    Status(u16, String),
    /// An Arr call failed.
    Arr(ArrError),
    /// Node has to answer.
    Forward(String),
}

pub(super) type Step<T> = Result<T, Fail>;

impl From<ArrError> for Fail {
    fn from(e: ArrError) -> Self {
        Self::Arr(e)
    }
}

/// The answer for a failure. A server that gave no answer is the route's
/// 502 with axios's message, as for any other `*arr` failure
/// (`_may_forward`, whether nothing was written yet, no longer matters).
pub(super) fn answer(ctx: &Ready<'_>, fail: Fail, _may_forward: bool) -> Outcome {
    match fail {
        Fail::Status(status, message) => ctx.error(status, &message),
        Fail::Forward(why) => Outcome::forward(why),
        Fail::Arr(e) => {
            let (status, message) = e.route_error(502);
            let mut body = Map::new();
            body.insert(String::from("message"), message);
            ctx.json_with(status, &Value::Object(body))
        }
    }
}

/// The resolved media item and its Arr.
#[derive(Debug, Clone)]
pub(super) struct Context {
    pub(super) media_id: i64,
    /// The title's TMDB id.
    pub(super) tmdb_id: i64,
    pub(super) is4k: bool,
    pub(super) radarr: bool,
    pub(super) external_id: i64,
    pub(super) service_id: i64,
    pub(super) service_name: Option<Value>,
    pub(super) native_url: Option<String>,
    pub(super) server: Value,
}

impl Context {
    pub(super) const fn service(&self) -> &'static str {
        if self.radarr {
            "radarr"
        } else {
            "sonarr"
        }
    }

    pub(super) fn arr<'a>(&'a self, ctx: &'a Ready<'_>) -> ArrServer<'a> {
        ArrServer {
            client: &ctx.state.outbound,
            server: &self.server,
            timeout_ms: timeout_ms(&ctx.settings),
            api_name: if self.radarr { "Radarr" } else { "Sonarr" },
        }
    }

    /// A token record for this context.
    pub(super) const fn token(&self, user_id: i64, kind: &'static str, value: Value) -> Token {
        Token {
            user_id,
            media_id: self.media_id,
            is4k: self.is4k,
            service: self.service(),
            external_id: self.external_id,
            kind,
            value,
            episode_id: None,
            season_number: None,
        }
    }

    /// `{ type, name }`.
    fn service_json(&self) -> Value {
        let mut out = Map::new();
        out.insert(String::from("type"), Value::from(self.service()));
        if let Some(name) = &self.service_name {
            out.insert(String::from("name"), name.clone());
        }
        Value::Object(out)
    }
}

/// `safeExternalUrl`: an `http(s)` external URL as `new URL(v).toString()`
/// prints it.
fn safe_external_url(value: Option<&Value>) -> Option<String> {
    let text = value.and_then(Value::as_str).filter(|s| !s.is_empty())?;
    let url = reqwest::Url::parse(text).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.to_string())
}

/// `resolveContext(mediaId, is4k)`.
pub(super) async fn resolve(ctx: &Ready<'_>, media_id: i64, is4k: bool) -> Step<Context> {
    let media = load_media(ctx, media_id)
        .await
        .map_err(Fail::Forward)?
        .ok_or_else(|| Fail::Status(404, String::from("Media does not exist.")))?;
    let (service_id, external_id) = if is4k {
        (media.service_id4k, media.external_service_id4k)
    } else {
        (media.service_id, media.external_service_id)
    };
    let (Some(service_id), Some(external_id)) = (service_id, external_id) else {
        return Err(Fail::Status(
            409,
            String::from("This media is not mapped to a Servarr instance."),
        ));
    };
    let radarr = media.media_type == "movie";
    let (section, name) = if radarr {
        ("/radarr", "Radarr")
    } else {
        ("/sonarr", "Sonarr")
    };
    let server = ctx
        .settings
        .get(section)
        .and_then(Value::as_array)
        .and_then(|list| {
            list.iter()
                .find(|s| s.get("id").and_then(Value::as_i64) == Some(service_id))
        })
        .cloned()
        .ok_or_else(|| {
            Fail::Status(
                409,
                format!("The mapped {name} instance is no longer configured."),
            )
        })?;
    Ok(Context {
        media_id: media.id,
        tmdb_id: media.tmdb_id,
        is4k,
        radarr,
        external_id,
        service_id,
        service_name: server.get("name").cloned(),
        native_url: safe_external_url(server.get("externalUrl")),
        server,
    })
}

/// `getToken(token, context, userId, kind)`.
pub(super) fn redeem(token: &str, c: &Context, user_id: i64, kind: &str) -> Step<Token> {
    servarrtokens::get(token)
        .filter(|t| {
            t.user_id == user_id
                && t.media_id == c.media_id
                && t.is4k == c.is4k
                && t.service == c.service()
                && t.external_id == c.external_id
                && t.kind == kind
        })
        .ok_or_else(|| {
            Fail::Status(
                409,
                String::from("This operation has expired. Refresh and try again."),
            )
        })
}

/// The query keys a route accepts, decoded; repeated, unknown or
/// undecodable ones are the validator's.
pub(super) fn query(ctx: &Ready<'_>, allowed: &[&str]) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    for pair in ctx
        .req
        .uri
        .query()
        .unwrap_or("")
        .split('&')
        .filter(|p| !p.is_empty())
    {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if !allowed.contains(&key) || out.iter().any(|(k, _)| k == key) {
            return Err(String::from("a query the validator judges"));
        }
        let value = super::user::decode_query_value(value)
            .ok_or_else(|| String::from("a query value the validator judges"))?;
        out.push((key.to_owned(), value));
    }
    Ok(out)
}

pub(super) fn query_value<'a>(q: &'a [(String, String)], key: &str) -> Option<&'a str> {
    q.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// `parseIs4k(req.query.is4k)` after the validator's boolean coercion.
pub(super) fn query_is4k(q: &[(String, String)]) -> Result<bool, String> {
    match query_value(q, "is4k") {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(String::from("is4k isn't a boolean")),
    }
}

/// The body as an object.
pub(super) fn body<'a>(ctx: &'a Ready<'_>) -> Result<&'a Map<String, Value>, String> {
    match &ctx.body {
        Some(Value::Object(map)) => Ok(map),
        _ => Err(String::from("a body that isn't an object")),
    }
}

/// A boolean body field as the validator lets it through.
pub(super) fn body_flag(body: &Map<String, Value>, key: &str) -> Result<bool, String> {
    match body.get(key) {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("{key} isn't a boolean")),
    }
}

/// A required string body field.
pub(super) fn body_text<'a>(body: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    body.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{key} isn't a string; the validator decides"))
}

/// `a?.b?.c`: `None` (undefined) as soon as a step isn't an object.
pub(super) fn chain(value: &Value, keys: &[&str]) -> Option<Value> {
    let mut current = value;
    for key in keys {
        current = current.as_object()?.get(*key)?;
    }
    Some(current.clone())
}

/// `a || b`.
pub(super) fn js_or(a: Option<&Value>, b: Option<&Value>) -> Option<Value> {
    if truthy(a) {
        a.cloned()
    } else {
        b.cloned()
    }
}

/// `v ?? []`.
pub(super) fn or_empty_list(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => Value::Array(Vec::new()),
        Some(other) => other.clone(),
    }
}

/// Insert unless `undefined`.
pub(super) fn put(out: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        out.insert(key.to_owned(), value);
    }
}

/// `episodeQueueStatus(item)`; `Err` where the call would throw.
fn episode_queue_status(item: &Value) -> Result<Option<&'static str>, ()> {
    let status = match item.get("status") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.to_lowercase()),
        Some(_) => return Err(()),
    };
    let warning = item.get("trackedDownloadStatus") == Some(&Value::from("warning"));
    Ok(match status.as_deref() {
        Some("completed") if warning => Some("manual-import"),
        Some("importing") => Some("importing"),
        Some("downloading") => Some("downloading"),
        Some("queued" | "paused" | "delay") => Some("queued"),
        _ => None,
    })
}

/// `GET /media/{id}/servarr/context`.
fn context<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        if let Err(why) = ctx.authenticated(MANAGE_REQUESTS) {
            return Outcome::forward(why);
        }
        let q = match query(ctx, &["is4k"]) {
            Ok(q) => q,
            Err(why) => return Outcome::forward(why),
        };
        let (id, is4k) = match (ctx.path_id(2), query_is4k(&q)) {
            (Ok(id), Ok(is4k)) => (id, is4k),
            (Err(why), _) => return Outcome::forward(why),
            (_, Err(why)) => return Outcome::forward(why),
        };
        match context_json(ctx, id, is4k).await {
            Ok(body) => ctx.json(&body),
            Err(fail) => answer(ctx, fail, true),
        }
    })
}

async fn context_json(ctx: &Ready<'_>, id: i64, is4k: bool) -> Step<Value> {
    let c = resolve(ctx, id, is4k).await?;
    let mut out = Map::new();
    out.insert(String::from("mediaId"), Value::from(c.media_id));
    out.insert(
        String::from("mediaType"),
        Value::from(if c.radarr { "movie" } else { "tv" }),
    );
    out.insert(String::from("is4k"), Value::Bool(c.is4k));
    out.insert(String::from("service"), c.service_json());
    put(&mut out, "nativeUrl", c.native_url.clone().map(Value::from));
    if c.radarr {
        return Ok(Value::Object(out));
    }
    let arr = c.arr(ctx);
    let series_path = format!("/series/{}", c.external_id);
    let files_query = [("seriesId", c.external_id.to_string())];
    let (series, episodes, queue, files) = tokio::join!(
        arr.get(&series_path, &[]),
        arr.episodes(c.external_id),
        arr.series_queue(c.external_id),
        arr.get("/episodefile", &files_query)
    );
    // The files' tracks are extra: without them the panel still works.
    let tracks_by_file: Vec<(i64, Value)> = files
        .ok()
        .and_then(|files| files.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|file| {
            let id = file.get("id").and_then(Value::as_i64)?;
            Some((id, crate::sonarrfiles::file_tracks(file)?))
        })
        .collect();
    let now = crate::clock::now_millis();
    let series = series.map_err(|e| e.wrapped("[Sonarr] Failed to retrieve series by ID: "))?;
    put(
        &mut out,
        "seasonOrder",
        crate::sonarrmeta::season_order(&series),
    );
    let episodes = episodes?;
    let queue = queue?;
    let odd = || Fail::Forward(String::from("a Sonarr shape the handler would trip over"));
    if queue.iter().any(Value::is_null) {
        return Err(odd());
    }
    // Sonarr filters by series already; the check stays for a server that
    // ignores the parameter.
    let queue: Vec<Value> = queue
        .into_iter()
        .filter(|item| item.get("seriesId").and_then(Value::as_i64) == Some(c.external_id))
        .collect();
    let mut status_by_episode: Vec<(Value, Option<&'static str>)> = Vec::new();
    for item in &queue {
        // Sonarr 5 lists a multi-episode download once with all episodes.
        for episode in crate::sonarrv5::queue_item_episodes(item) {
            let Some(episode_id) = episode.get("id").filter(|v| truthy(Some(v))) else {
                continue;
            };
            let status = episode_queue_status(item).map_err(|()| odd())?;
            status_by_episode.retain(|(k, _)| k != episode_id);
            status_by_episode.push((episode_id.clone(), status));
        }
    }
    let Some(seasons) = series.get("seasons").and_then(Value::as_array) else {
        return Err(odd());
    };
    if episodes.iter().any(|e| !e.is_object()) || seasons.iter().any(|s| !s.is_object()) {
        return Err(odd());
    }
    let seasons: Vec<Value> = seasons
        .iter()
        .map(|season| {
            let number = season.get("seasonNumber");
            let list: Vec<Value> = episodes
                .iter()
                .filter(|e| e.get("seasonNumber") == number)
                .map(|e| {
                    let entry = e
                        .get("id")
                        .and_then(|id| status_by_episode.iter().find(|(k, _)| k == id));
                    context_episode(
                        e,
                        entry.and_then(|(_, s)| *s),
                        entry.is_some(),
                        &tracks_by_file,
                        now,
                    )
                })
                .collect();
            let mut s = season.as_object().cloned().unwrap_or_default();
            s.extend(crate::sonarrfiles::season_files(season));
            s.insert(String::from("episodes"), Value::Array(list));
            Value::Object(s)
        })
        .collect();
    out.insert(String::from("seasons"), Value::Array(seasons));
    Ok(Value::Object(out))
}

/// An episode as the context lists it: Sonarr's own, with its queue
/// status (`queued` when Sonarr's queue has it at all), `grabStalled`
/// when Sonarr 5 grabbed it long ago and it never arrived, and the
/// `tracks` of its file.
fn context_episode(
    episode: &Value,
    status: Option<&'static str>,
    queued: bool,
    tracks_by_file: &[(i64, Value)],
    now: i64,
) -> Value {
    let mut e = episode.as_object().cloned().unwrap_or_default();
    for key in ["queueStatus", "grabStalled", "tracks"] {
        e.shift_remove(key);
    }
    if let Some(s) = status {
        e.insert(String::from("queueStatus"), Value::from(s));
    }
    if crate::sonarrfiles::stalled_grab(episode, queued, now).is_some() {
        e.insert(String::from("grabStalled"), Value::Bool(true));
    }
    let tracks = e
        .get("episodeFileId")
        .and_then(Value::as_i64)
        .filter(|_| truthy(e.get("hasFile")))
        .and_then(|id| tracks_by_file.iter().find(|(f, _)| *f == id));
    if let Some((_, t)) = tracks {
        e.insert(String::from("tracks"), t.clone());
    }
    Value::Object(e)
}

/// One release as the search answers it, with its token. `otherTmdbId` is
/// the TMDB id the indexer announced for the release when it isn't the
/// title's (`tmdb_id`): Sonarr 5 (from 5.0.0.3119) and Radarr pass it on.
fn release_json(token: String, release: &Value, tmdb_id: i64) -> Value {
    let mut out = Map::new();
    out.insert(String::from("token"), Value::from(token));
    put(&mut out, "title", release.get("title").cloned());
    put(
        &mut out,
        "quality",
        chain(release, &["quality", "quality", "name"]),
    );
    for key in ["size", "ageHours", "indexer", "protocol", "seeders"] {
        put(&mut out, key, release.get(key).cloned());
    }
    out.insert(
        String::from("rejections"),
        or_empty_list(release.get("rejections")),
    );
    put(
        &mut out,
        "rejected",
        js_or(release.get("rejected"), release.get("temporarilyRejected")),
    );
    put(
        &mut out,
        "downloadAllowed",
        release.get("downloadAllowed").cloned(),
    );
    put(&mut out, "rejectionDetails", rejection_details(release));
    put(&mut out, "history", release_history(release));
    put(&mut out, "otherTmdbId", other_tmdb_id(release, tmdb_id));
    if truthy(release.get("multiSeason")) {
        out.insert(String::from("multiSeason"), Value::Bool(true));
        put(
            &mut out,
            "seasonNumbers",
            release
                .get("seasonNumbers")
                .filter(|v| v.is_array())
                .cloned(),
        );
    }
    Value::Object(out)
}

/// The release's announced TMDB id, when there is one and it isn't
/// `tmdb_id`. Indexers that announce none send 0.
fn other_tmdb_id(release: &Value, tmdb_id: i64) -> Option<Value> {
    release
        .get("tmdbId")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0 && *id != tmdb_id)
        .map(Value::from)
}

/// Sonarr 5's typed rejections (`{ message, code, type }`), text fields
/// only; `None` on Sonarr 4 and Radarr, which send only the messages.
fn rejection_details(release: &Value) -> Option<Value> {
    let list: Vec<Value> = release
        .get("rejectionDetails")?
        .as_array()?
        .iter()
        .filter_map(|detail| {
            let detail = detail.as_object()?;
            let mut out = Map::new();
            for key in ["message", "code", "type"] {
                if let Some(text) = detail.get(key).filter(|v| v.is_string()) {
                    out.insert(key.to_owned(), text.clone());
                }
            }
            out.contains_key("message").then_some(Value::Object(out))
        })
        .collect();
    (!list.is_empty()).then_some(Value::Array(list))
}

/// Sonarr 5's history of the release: when it was grabbed before and when
/// that download failed.
fn release_history(release: &Value) -> Option<Value> {
    let history = release.get("history")?.as_object()?;
    let mut out = Map::new();
    for key in ["grabbed", "failed"] {
        if let Some(at) = history.get(key).filter(|v| v.is_string()) {
            out.insert(key.to_owned(), at.clone());
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// The episodes Sonarr mapped the release to (`mappedEpisodeInfo`), when
/// it mapped it to this series and every one of them is among `episodes`:
/// a multi-season pack's every season on Sonarr 5, both episodes of a
/// double episode.
fn mapped_episode_ids(release: &Value, series_id: i64, episodes: &[Value]) -> Option<Vec<Value>> {
    if release
        .get("mappedSeriesId")
        .and_then(Value::as_i64)
        .is_some_and(|id| id != series_id)
    {
        return None;
    }
    let ids = release
        .get("mappedEpisodeInfo")?
        .as_array()?
        .iter()
        .map(|e| e.get("id").and_then(Value::as_i64))
        .collect::<Option<Vec<_>>>()?;
    let known = |id: i64| {
        episodes
            .iter()
            .any(|e| e.get("id").and_then(Value::as_i64) == Some(id))
    };
    if ids.is_empty() || !ids.iter().all(|id| known(*id)) {
        return None;
    }
    let mut unique: Vec<Value> = Vec::new();
    for id in ids {
        let id = Value::from(id);
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    Some(unique)
}

/// The search target of `GET /releases` for a series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Episode(i64),
    Season(i64),
    Missing,
}

fn release_target(q: &[(String, String)]) -> Result<Target, String> {
    let int = |key: &str| -> Result<Option<i64>, String> {
        query_value(q, key).map_or(Ok(None), |v| {
            super::blocklist::plain_integer(v)
                .map(Some)
                .ok_or_else(|| format!("{key} isn't a plain integer"))
        })
    };
    let episode = int("episodeId")?;
    let season = int("seasonNumber")?;
    Ok(match (query_value(q, "target"), episode, season) {
        (Some("episode"), Some(id), _) => Target::Episode(id),
        (Some("season"), _, Some(n)) => Target::Season(n),
        (None | Some("episode" | "season"), _, _) => Target::Missing,
        (Some(_), _, _) => return Err(String::from("target outside the enum")),
    })
}

/// `GET /media/{id}/servarr/releases`.
fn releases<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let user_id = match ctx.authenticated(MANAGE_REQUESTS) {
            Ok(user) => user.id,
            Err(why) => return Outcome::forward(why),
        };
        let parsed = query(ctx, &["is4k", "target", "episodeId", "seasonNumber"])
            .map_err(super::Fallback::from)
            .and_then(|q| Ok((ctx.path_id(2)?, query_is4k(&q)?, release_target(&q)?)));
        let (id, is4k, target) = match parsed {
            Ok(p) => p,
            Err(why) => return Outcome::forward(why),
        };
        match search(ctx, id, is4k, target, user_id).await {
            Ok(body) => ctx.json(&body),
            Err(fail) => answer(ctx, fail, true),
        }
    })
}

async fn search(ctx: &Ready<'_>, id: i64, is4k: bool, target: Target, user_id: i64) -> Step<Value> {
    let c = resolve(ctx, id, is4k).await?;
    let arr = c.arr(ctx);
    let timeout = arr.release_search_timeout();
    let (path_query, episode_id, season_number) = if c.radarr {
        (vec![("movieId", c.external_id.to_string())], None, None)
    } else {
        match target {
            Target::Episode(episode_id) => {
                let episodes = arr.episodes(c.external_id).await?;
                if !episodes
                    .iter()
                    .any(|e| e.get("id").and_then(Value::as_i64) == Some(episode_id))
                {
                    return Err(Fail::Status(
                        400,
                        String::from("Episode does not belong to this series."),
                    ));
                }
                (
                    vec![("episodeId", episode_id.to_string())],
                    Some(episode_id),
                    None,
                )
            }
            Target::Season(n) => (
                vec![
                    ("seriesId", c.external_id.to_string()),
                    ("seasonNumber", n.to_string()),
                ],
                None,
                Some(n),
            ),
            Target::Missing => {
                return Err(Fail::Status(
                    400,
                    String::from("Select an episode or season to search."),
                ))
            }
        }
    };
    let found = arr
        .request(Method::GET, "/release", &path_query, None, timeout)
        .await?;
    let Some(list) = found.as_array().filter(|l| l.iter().all(Value::is_object)) else {
        return Err(Fail::Forward(String::from(
            "a release list the handler would trip over",
        )));
    };
    let results: Vec<Value> = list
        .iter()
        .map(|release| {
            let mut token = c.token(user_id, "release", release.clone());
            token.episode_id = episode_id;
            token.season_number = season_number;
            release_json(servarrtokens::issue(token, 1500), release, c.tmdb_id)
        })
        .collect();
    let mut out = Map::new();
    out.insert(String::from("results"), Value::Array(results));
    Ok(Value::Object(out))
}

/// `releaseGrabRequest` folded into `grabRelease`'s body. A forced Sonarr
/// grab overrides to `episode_ids` only, never to the release's own
/// unchecked mapping.
fn grab_body(
    release: &Value,
    radarr: bool,
    external_id: i64,
    episode_ids: Option<&[Value]>,
    acknowledge: bool,
) -> Value {
    let mut body = Map::new();
    put(&mut body, "guid", release.get("guid").cloned());
    put(&mut body, "indexerId", release.get("indexerId").cloned());
    body.insert(
        String::from(if radarr { "movieId" } else { "seriesId" }),
        Value::from(external_id),
    );
    let ids = episode_ids.unwrap_or_default();
    if acknowledge
        && truthy(release.get("quality"))
        && truthy(release.get("languages"))
        && (radarr || !ids.is_empty())
    {
        if !radarr {
            body.insert(String::from("episodeIds"), Value::Array(ids.to_vec()));
        }
        body.insert(String::from("shouldOverride"), Value::Bool(true));
        put(&mut body, "quality", release.get("quality").cloned());
        put(&mut body, "languages", release.get("languages").cloned());
    }
    Value::Object(body)
}

/// `POST /media/{id}/servarr/releases`.
fn grab<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let user_id = match ctx
            .no_query()
            .and_then(|()| ctx.authenticated(MANAGE_REQUESTS))
        {
            Ok(user) => user.id,
            Err(why) => return Outcome::forward(why),
        };
        let parsed = body(ctx).map_err(super::Fallback::from).and_then(|b| {
            Ok((
                ctx.path_id(2)?,
                body_text(b, "token")?.to_owned(),
                body_flag(b, "is4k")?,
                body_flag(b, "acknowledgeRejections")?,
            ))
        });
        let (id, token, is4k, acknowledge) = match parsed {
            Ok(p) => p,
            Err(why) => return Outcome::forward(why),
        };
        match grab_release(ctx, id, &token, is4k, acknowledge, user_id).await {
            Ok(()) => {
                let mut out = Map::new();
                out.insert(String::from("accepted"), Value::Bool(true));
                ctx.json(&Value::Object(out))
            }
            Err(fail) => answer(ctx, fail, false),
        }
    })
}

/// The episodes a forced Sonarr grab overrides to, given the series'
/// episodes. Sonarr's own mapping wins only when it covers what was
/// searched: the searched episode, or an episode of the searched season.
/// So a double episode keeps both episodes and a pack spanning seasons
/// keeps every season. Sonarr also answers releases it mapped to other
/// episodes (rejected as the wrong episode or season); those go to the
/// searched episode, or the searched season's episodes, as on Sonarr 4.
/// Empty when the searched season has no episodes.
fn forced_ids(
    release: &Value,
    series_id: i64,
    episodes: &[Value],
    episode_id: Option<i64>,
    season_number: Option<i64>,
) -> Vec<Value> {
    let in_season = |id: Option<i64>, n: i64| {
        episodes.iter().any(|e| {
            e.get("id").and_then(Value::as_i64) == id
                && e.get("seasonNumber").and_then(Value::as_i64) == Some(n)
        })
    };
    let covers_target = |ids: &[Value]| match (episode_id, season_number) {
        (Some(target), _) => ids.iter().any(|id| id.as_i64() == Some(target)),
        (None, Some(n)) => ids.iter().any(|id| in_season(id.as_i64(), n)),
        // Every Sonarr search has a target; the mapping is this series'.
        (None, None) => true,
    };
    if let Some(ids) = mapped_episode_ids(release, series_id, episodes) {
        if covers_target(&ids) {
            return ids;
        }
    }
    if let Some(episode_id) = episode_id {
        return vec![Value::from(episode_id)];
    }
    let season = season_number.map(Value::from).or_else(|| {
        release
            .get("seasonNumber")
            .filter(|v| !v.is_null())
            .cloned()
    });
    episodes
        .iter()
        .filter(|e| {
            season.as_ref().map_or_else(
                || {
                    e.get("seasonNumber")
                        .and_then(Value::as_f64)
                        .is_some_and(|n| n > 0.0)
                },
                |n| e.get("seasonNumber") == Some(n),
            )
        })
        .map(|e| e.get("id").cloned().unwrap_or(Value::Null))
        .collect()
}

/// `forced_ids` for a redeemed release token, fetching the series'
/// episodes when the answer depends on them.
async fn forced_episode_ids(c: &Context, arr: &ArrServer<'_>, record: &Token) -> Step<Vec<Value>> {
    let release = &record.value;
    let mapped_any = release
        .get("mappedEpisodeInfo")
        .and_then(Value::as_array)
        .is_some_and(|list| !list.is_empty());
    let episodes = if mapped_any || record.episode_id.is_none() {
        match (arr.episodes(c.external_id).await, record.episode_id) {
            (Ok(episodes), _) => episodes,
            // Sonarr's mapping can't be checked without the episodes; an
            // episode search still has its target.
            (Err(e), Some(episode_id)) => {
                tracing::warn!(
                    "Could not read the episodes of media {}, grabbing the searched episode: {}",
                    c.media_id,
                    e.message()
                );
                return Ok(vec![Value::from(episode_id)]);
            }
            (Err(e), None) => return Err(Fail::Arr(e)),
        }
    } else {
        Vec::new()
    };
    Ok(forced_ids(
        release,
        c.external_id,
        &episodes,
        record.episode_id,
        record.season_number,
    ))
}

async fn grab_release(
    ctx: &Ready<'_>,
    id: i64,
    token: &str,
    is4k: bool,
    acknowledge: bool,
    user_id: i64,
) -> Step<()> {
    let c = resolve(ctx, id, is4k).await?;
    let record = redeem(token, &c, user_id, "release")?;
    let release = &record.value;
    let rejected = truthy(release.get("rejected")) || truthy(release.get("temporarilyRejected"));
    if !(truthy(release.get("downloadAllowed")) || rejected) {
        return Err(Fail::Status(
            409,
            String::from("This release cannot be downloaded by the configured client."),
        ));
    }
    if rejected && !acknowledge {
        return Err(Fail::Status(
            409,
            String::from("Confirm the release rejection warnings before grabbing."),
        ));
    }
    let arr = c.arr(ctx);
    let episode_ids = if !c.radarr && acknowledge {
        let ids = forced_episode_ids(&c, &arr, &record).await?;
        // Without episodes of this series to override to, the grab would
        // go wherever Sonarr mapped the release, another series included.
        if ids.is_empty() {
            return Err(Fail::Status(
                409,
                String::from(
                    "This release can't be matched to an episode of this series, so it can't be downloaded anyway.",
                ),
            ));
        }
        Some(ids)
    } else {
        None
    };
    let body = grab_body(
        release,
        c.radarr,
        c.external_id,
        episode_ids.as_deref(),
        acknowledge,
    );
    tracing::info!(
        "Grabbing Servarr release for media {}: {}",
        c.media_id,
        crate::media::js_string(release.get("title"))
    );
    if let Err(e) = arr
        .request(Method::POST, "/release", &[], Some(&body), arr.timeout_ms)
        .await
    {
        tracing::error!(
            "Servarr rejected the release grab for media {}: {}",
            c.media_id,
            e.message()
        );
        return Err(Fail::Arr(e));
    }
    servarrtokens::remove(token);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn grab_bodies() {
        let release = json!({
            "guid": "g", "indexerId": 4, "quality": {"quality": {"name": "HD"}},
            "languages": [{"id": 1}], "mappedEpisodeInfo": [{"id": 11}, {"id": 12}]
        });
        assert_eq!(
            grab_body(&release, false, 7, None, false),
            json!({"guid": "g", "indexerId": 4, "seriesId": 7}),
            "a plain grab"
        );
        assert_eq!(
            grab_body(&release, false, 7, Some(&[json!(3)]), true),
            json!({"guid": "g", "indexerId": 4, "seriesId": 7, "episodeIds": [3], "shouldOverride": true, "quality": {"quality": {"name": "HD"}}, "languages": [{"id": 1}]}),
            "a forced grab with the chosen episodes"
        );
        assert_eq!(
            grab_body(&release, false, 7, Some(&[]), true),
            json!({"guid": "g", "indexerId": 4, "seriesId": 7}),
            "never the release's unchecked mapping when none were chosen"
        );
        assert_eq!(
            grab_body(&release, false, 7, None, true),
            json!({"guid": "g", "indexerId": 4, "seriesId": 7}),
            "nor without a choice"
        );
        assert_eq!(
            grab_body(&json!({"guid": "g"}), true, 9, None, true),
            json!({"guid": "g", "movieId": 9}),
            "no quality, no override"
        );
    }

    #[test]
    fn forced_grab_keeps_the_mapped_episodes() {
        let series = [json!({"id": 11}), json!({"id": 12}), json!({"id": 21})];
        // A Sonarr 5 multi-season pack found by a season 1 search.
        let pack = json!({"mappedSeriesId": 7, "mappedEpisodeInfo": [
            {"id": 11, "seasonNumber": 1}, {"id": 12, "seasonNumber": 1}, {"id": 21, "seasonNumber": 2}
        ]});
        assert_eq!(
            mapped_episode_ids(&pack, 7, &series),
            Some(vec![json!(11), json!(12), json!(21)]),
            "every season of the pack"
        );
        assert_eq!(
            mapped_episode_ids(&pack, 8, &series),
            None,
            "mapped to another series"
        );
        assert_eq!(
            mapped_episode_ids(&pack, 7, &series[..2]),
            None,
            "an episode the series doesn't list"
        );
        assert_eq!(
            mapped_episode_ids(&json!({"mappedEpisodeInfo": []}), 7, &series),
            None,
            "unmapped"
        );
        assert_eq!(
            mapped_episode_ids(
                &json!({"mappedEpisodeInfo": [{"id": 12}, {"id": 12}]}),
                7,
                &series
            ),
            Some(vec![json!(12)]),
            "no series id on the release, duplicates dropped"
        );
        assert_eq!(
            mapped_episode_ids(&json!({"mappedEpisodeInfo": [{"title": "x"}]}), 7, &series),
            None,
            "no ids"
        );
    }

    #[test]
    fn forced_grab_goes_to_the_searched_target() {
        let ep = |id: i64, season: i64| json!({"id": id, "seasonNumber": season});
        let series = [ep(104, 1), ep(105, 1), ep(106, 1), ep(201, 2), ep(202, 2)];
        let mapped = |ids: &[(i64, i64)]| {
            let info: Vec<Value> = ids
                .iter()
                .map(|(id, season)| json!({"id": id, "seasonNumber": season}))
                .collect();
            json!({"mappedSeriesId": 7, "mappedEpisodeInfo": info})
        };

        // An episode search for S01E05.
        assert_eq!(
            forced_ids(&mapped(&[(105, 1), (106, 1)]), 7, &series, Some(105), None),
            vec![json!(105), json!(106)],
            "mapped includes the target: a double episode keeps both"
        );
        assert_eq!(
            forced_ids(&mapped(&[(106, 1)]), 7, &series, Some(105), None),
            vec![json!(105)],
            "mapped elsewhere (wrongEpisode): the searched episode, not E06"
        );
        assert_eq!(
            forced_ids(&mapped(&[(105, 1)]), 8, &series, Some(105), None),
            vec![json!(105)],
            "mapped to another series"
        );
        assert_eq!(
            forced_ids(&json!({}), 7, &[], Some(105), None),
            vec![json!(105)],
            "unmapped"
        );

        // A season 1 search.
        assert_eq!(
            forced_ids(
                &mapped(&[(104, 1), (105, 1), (106, 1), (201, 2), (202, 2)]),
                7,
                &series,
                None,
                Some(1)
            ),
            vec![json!(104), json!(105), json!(106), json!(201), json!(202)],
            "a pack spanning seasons keeps every season"
        );
        assert_eq!(
            forced_ids(&mapped(&[(201, 2), (202, 2)]), 7, &series, None, Some(1)),
            vec![json!(104), json!(105), json!(106)],
            "mapped to another season (wrongSeason): the searched season"
        );
        assert_eq!(
            forced_ids(&mapped(&[(201, 2)]), 7, &series, None, Some(3)),
            Vec::<Value>::new(),
            "a season without episodes: nothing to override to"
        );
    }

    #[test]
    fn release_details() {
        let release = json!({
            "title": "Show.S01-S02", "rejected": true, "multiSeason": true, "seasonNumbers": [1, 2],
            "rejections": ["Multi-season release, not grabbed automatically. Grab it from interactive search to import all seasons"],
            "rejectionDetails": [
                {"message": "Multi-season release, not grabbed automatically. Grab it from interactive search to import all seasons", "code": "multiSeason", "type": "permanent"},
                {"code": "noMessage"},
                {"message": "Blocklisted", "code": 3}
            ],
            "history": {"grabbed": "2026-10-30T10:00:00Z", "failed": null}
        });
        let out = release_json(String::from("tok"), &release, 1);
        assert_eq!(
            out.get("rejectionDetails"),
            Some(&json!([
                {"message": "Multi-season release, not grabbed automatically. Grab it from interactive search to import all seasons", "code": "multiSeason", "type": "permanent"},
                {"message": "Blocklisted"}
            ])),
            "text fields of the typed rejections"
        );
        assert_eq!(
            out.get("history"),
            Some(&json!({"grabbed": "2026-10-30T10:00:00Z"})),
            "grabbed, never failed"
        );
        assert_eq!(out.get("multiSeason"), Some(&json!(true)));
        assert_eq!(out.get("seasonNumbers"), Some(&json!([1, 2])));
        assert!(out.get("otherTmdbId").is_none(), "no TMDB id announced");
        let tmdb = |id: Value| {
            release_json(
                String::from("tok"),
                &json!({"title": "t", "tmdbId": id}),
                1396,
            )
            .get("otherTmdbId")
            .cloned()
        };
        assert_eq!(tmdb(json!(1399)), Some(json!(1399)), "another title");
        assert_eq!(tmdb(json!(1396)), None, "this title");
        assert_eq!(tmdb(json!(0)), None, "none announced");
        let v4 = release_json(
            String::from("tok"),
            &json!({"title": "t", "rejections": ["x"], "seasonNumbers": [1, 2], "history": {}}),
            1,
        );
        assert_eq!(
            v4,
            json!({"token": "tok", "title": "t", "rejections": ["x"]}),
            "Sonarr 4: messages only"
        );
    }

    #[test]
    fn query_helpers() {
        let q = vec![
            (String::from("target"), String::from("episode")),
            (String::from("episodeId"), String::from("12")),
        ];
        assert_eq!(release_target(&q), Ok(Target::Episode(12)), "episode");
        let q = vec![(String::from("target"), String::from("episode"))];
        assert_eq!(release_target(&q), Ok(Target::Missing), "no episode id");
        let q = vec![(String::from("target"), String::from("x"))];
        assert!(release_target(&q).is_err(), "enum");
        assert_eq!(
            safe_external_url(Some(&json!("http://Radarr.example:7878"))),
            Some(String::from("http://radarr.example:7878/")),
            "normalised"
        );
        assert_eq!(safe_external_url(Some(&json!("ftp://x"))), None, "not http");
        let item = json!({"status": "Completed", "trackedDownloadStatus": "warning"});
        assert_eq!(
            episode_queue_status(&item),
            Ok(Some("manual-import")),
            "manual import"
        );
        let release = json!({"title": "t", "rejected": false});
        let out = release_json(String::from("tok"), &release, 1);
        assert_eq!(
            out,
            json!({"token": "tok", "title": "t", "rejections": []}),
            "false || undefined is undefined"
        );
    }

    #[test]
    fn context_episodes() {
        let now = crate::clock::parse_date_millis("2026-11-05T12:00:00Z").unwrap_or_default();
        let tracks = vec![(
            9,
            json!({"audioLanguages": ["jpn"], "subtitleLanguages": ["eng"]}),
        )];
        let downloaded = json!({"id": 1, "hasFile": true, "monitored": true, "episodeFileId": 9, "tracks": "stale"});
        assert_eq!(
            context_episode(&downloaded, None, false, &tracks, now),
            json!({"id": 1, "hasFile": true, "monitored": true, "episodeFileId": 9,
                   "tracks": {"audioLanguages": ["jpn"], "subtitleLanguages": ["eng"]}})
        );
        let lost = json!({"id": 2, "hasFile": false, "monitored": true, "episodeFileId": 0, "grabDate": "2026-11-04T12:00:00Z"});
        assert_eq!(
            context_episode(&lost, None, false, &tracks, now).get("grabStalled"),
            Some(&json!(true))
        );
        let queued = context_episode(&lost, Some("downloading"), true, &tracks, now);
        assert_eq!(queued.get("grabStalled"), None, "still in the queue");
        assert_eq!(queued.get("queueStatus"), Some(&json!("downloading")));
        assert_eq!(
            context_episode(&lost, None, true, &tracks, now).get("grabStalled"),
            None,
            "queued without a status"
        );
        let sonarr4 =
            json!({"id": 3, "hasFile": false, "monitored": true, "queueStatus": "queued"});
        assert_eq!(
            context_episode(&sonarr4, None, false, &[], now),
            json!({"id": 3, "hasFile": false, "monitored": true})
        );
    }
}
