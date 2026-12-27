//! `server/routes/media.ts` beyond the list.
//!
//! Deleting a media item or its files, setting its status by hand, and
//! Tautulli watch data. Status changes go through `mediasave`, which
//! reproduces `MediaSubscriber` (request approval and completion,
//! availability notifications).

use std::future::Future;
use std::pin::Pin;

use axum::http::Method;
use serde_json::{Map, Value};

use super::arrcall::{ArrError, ArrServer};
use super::mediasave::{self, MediaEdit, M_AVAILABLE, M_DELETED, M_PARTIAL};
use super::{params, Fallback, Outcome, Ready, Table, ADMIN};
use crate::db::{Bind, Db, MediaRow};
use crate::dbtx::Exec;
use crate::downloads::Downloads;
use crate::jobs::syncutil::Tx;
use crate::media::{js_string, tracks_downloads};
use crate::serviceslot::{self, button_label, default_servers, opted_in};
use crate::settings::public::truthy;

type Native<'a> = Pin<Box<dyn Future<Output = Outcome> + Send + 'a>>;

/// `Permission.MANAGE_REQUESTS`.
pub(super) const MANAGE_REQUESTS: i64 = 16;
/// `MediaStatus.UNKNOWN`, `PENDING`, `PROCESSING`, `BLOCKLISTED`.
const M_UNKNOWN: i64 = 1;
const M_PENDING: i64 = 2;
const M_PROCESSING: i64 = 3;
const M_BLOCKLISTED: i64 = 6;

/// This module's routes.
pub(super) const ROUTES: &Table = &[
    ("/api/v1/media/{id}", Method::DELETE, delete_media),
    ("/api/v1/media/{id}/{status}", Method::POST, set_status),
    ("/api/v1/media/{id}/file", Method::DELETE, delete_file),
    ("/api/v1/media/{id}/watch_data", Method::GET, watch_data),
];

macro_rules! try_forward {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(why) => return Outcome::forward(why),
        }
    };
}

/// One media row with its seasons.
pub(super) async fn load_media(ctx: &Ready<'_>, id: i64) -> Result<Option<MediaRow>, String> {
    ctx.state
        .db
        .media_by_ids(&[id], true)
        .await
        .map(|mut rows| rows.pop())
        .map_err(|e| format!("loading media {id} failed: {e:#}"))
}

/// `DELETE /media/{id}`: a blocklisted item only loses its service data;
/// anything else is removed with its seasons. A missing one is a 204 too.
fn delete_media<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.no_query());
        try_forward!(ctx.authenticated(MANAGE_REQUESTS));
        let id = try_forward!(ctx.path_id(0));
        let Some(media) = try_forward!(load_media(ctx, id).await) else {
            return Ready::no_content();
        };
        let result = if media.status == M_BLOCKLISTED {
            let mut edit = MediaEdit::new(media);
            mediasave::reset_service_data(&mut edit.after, None);
            mediasave::save(&mediasave::lc_of(ctx), &mut edit).await
        } else {
            remove_media(&ctx.state.db, id).await
        };
        match result {
            Ok(()) => Ready::no_content(),
            Err(e) => {
                tracing::error!("Something went wrong deleting media {id}: {e:#}");
                ctx.error(500, "Failed to delete media")
            }
        }
    })
}

/// `mediaRepository.remove(media)`: the eager seasons (cascade) first, in
/// one transaction.
async fn remove_media(db: &Db, id: i64) -> anyhow::Result<()> {
    let mut tx = Tx::begin(db).await?;
    tx.execute(
        r#"DELETE FROM "season" WHERE "mediaId" = ?1"#,
        &[Bind::Int(id)],
    )
    .await?;
    tx.execute(r#"DELETE FROM "media" WHERE "id" = ?1"#, &[Bind::Int(id)])
        .await?;
    tx.commit().await
}

/// The body of a status change: `is4k` as `String(is4k) === 'true'` reads
/// it (the validator only lets booleans through) and the season numbers
/// `available` marks on a series.
fn status_body(ctx: &Ready<'_>) -> Result<(bool, Option<Vec<i64>>), String> {
    let Some(Value::Object(body)) = &ctx.body else {
        return Err(String::from("a body that isn't an object"));
    };
    let is4k = match body.get("is4k") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(String::from("is4k isn't a boolean; the validator decides")),
    };
    let seasons = match body.get("seasons") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.get("seasonNumber").and_then(Value::as_i64))
            .collect::<Option<Vec<i64>>>(),
        Some(_) => None,
    };
    Ok((is4k, seasons))
}

/// `POST /media/{id}/{status}`.
fn set_status<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.no_query());
        try_forward!(ctx.authenticated(MANAGE_REQUESTS));
        let status = ctx.req.uri.path().rsplit('/').next().unwrap_or("");
        let target = match status {
            "available" => Some(M_AVAILABLE),
            "partial" => Some(M_PARTIAL),
            "processing" => Some(M_PROCESSING),
            "pending" => Some(M_PENDING),
            "unknown" => Some(M_UNKNOWN),
            "deleted" => None,
            _ => return Outcome::forward(String::from("the validator rejects other statuses")),
        };
        let id = try_forward!(ctx.path_id(1));
        let (is4k, seasons) = try_forward!(status_body(ctx));
        let Some(media) = try_forward!(load_media(ctx, id).await) else {
            return ctx.error(404, "Media does not exist.");
        };
        if status == "partial" && media.media_type == "movie" {
            return ctx.error(400, "Only series can be set to be partially available");
        }
        let mut edit = MediaEdit::new(media);
        if let Some(target) = target {
            if is4k {
                edit.after.status4k = target;
            } else {
                edit.after.status = target;
            }
        }
        if status == "available" && edit.after.media_type == "tv" {
            let Some(numbers) = seasons else {
                return Outcome::forward(String::from("seasons is not a list of numbered seasons"));
            };
            for number in numbers {
                edit.set_season_status(number, is4k, M_AVAILABLE);
            }
        }
        let downloads = downloads_for(&edit.before);
        if let Err(e) = mediasave::save(&mediasave::lc_of(ctx), &mut edit).await {
            tracing::error!("Saving media {id} failed: {e:#}");
            return ctx.error(500, &format!("{e:#}"));
        }
        ctx.json(&mediasave::saved_json(&edit, &ctx.settings, &downloads))
    })
}

/// The download tracker's items when the row's `@AfterLoad` reads them.
pub(super) fn downloads_for(media: &MediaRow) -> Downloads {
    if tracks_downloads(media) {
        Downloads::current()
    } else {
        Downloads::default()
    }
}

/// The `is4k` query of `DELETE /media/{id}/file`, as the validator lets it
/// through.
fn is4k_query(raw: Option<&str>) -> Result<bool, String> {
    match raw.unwrap_or("") {
        "" | "is4k=false" => Ok(false),
        "is4k=true" => Ok(true),
        _ => Err(String::from("a query the validator has to judge")),
    }
}

/// The `serviceId` of that query: the labelled server whose copy to delete.
///
/// Read from the query itself, so that a query nobody could make sense of
/// is refused rather than taken for the default copy's.
fn service_query(raw: Option<&str>) -> Result<Option<i64>, Fallback> {
    let mut service = None;
    let mut other = false;
    for pair in raw.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        match key {
            "serviceId" => {
                let id = params::integer(value).filter(|_| service.is_none());
                service = Some(
                    id.ok_or_else(|| Fallback::status(400, "serviceId must be one integer."))?,
                );
            }
            "is4k" => {}
            _ => other = true,
        }
    }
    if service.is_some() && other {
        return Err(Fallback::from("a query the validator has to judge"));
    }
    Ok(service)
}

/// The Radarr or Sonarr server a media item's files are deleted from: the
/// item's own server when it has one (server 0 included), else the default
/// for the quality. A recorded server that no longer exists gives `None`
/// rather than falling back to another server's copy, and so does a
/// labelled one, whose files are not the ones `media` describes.
fn file_server(
    settings: &crate::settings::Settings,
    media: &MediaRow,
    is4k: bool,
) -> Option<Value> {
    let servers = default_servers(settings, serviceslot::section(&media.media_type));
    let mut server = servers
        .iter()
        .find(|s| truthy(s.get("isDefault")) && s.get("is4k") == Some(&Value::Bool(is4k)));
    let specific = if is4k {
        media.service_id4k
    } else {
        media.service_id
    };
    if let Some(specific) = specific.filter(|id| *id >= 0) {
        if server.and_then(|s| s.get("id")).and_then(Value::as_i64) != Some(specific) {
            server = servers
                .iter()
                .find(|s| s.get("id").and_then(Value::as_i64) == Some(specific));
        }
    }
    server.cloned()
}

/// `network.apiRequestTimeout` as axios reads it.
pub(super) fn timeout_ms(settings: &crate::settings::Settings) -> u64 {
    settings
        .get("/network/apiRequestTimeout")
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// `removeMovie` / `removeSeries`: look the title up by its external id
/// and delete it with its files; one Arr no longer has is fine.
async fn remove_from_arr(arr: &ArrServer<'_>, lookup: &str, kind: &str) -> Result<(), ArrError> {
    let found = arr
        .get(&format!("/{kind}/lookup"), &[("term", lookup.to_owned())])
        .await?;
    let Some(first) = found.get(0).filter(|v| !v.is_null()) else {
        return Err(ArrError::Plain(String::from("not found"), false));
    };
    let Some(arr_id) = first.get("id").filter(|v| truthy(Some(v))) else {
        tracing::info!("[{}] Title not in library, nothing to remove", arr.api_name);
        return Ok(());
    };
    delete_title(arr, &js_string(Some(arr_id)), kind, true).await
}

/// Delete a title of an Arr, together with its folder (`delete_files`) or
/// not; one it no longer has is fine.
async fn delete_title(
    arr: &ArrServer<'_>,
    arr_id: &str,
    kind: &str,
    delete_files: bool,
) -> Result<(), ArrError> {
    match arr
        .request(
            Method::DELETE,
            &format!("/{kind}/{arr_id}"),
            &[
                ("deleteFiles", delete_files.to_string()),
                ("addImportExclusion", String::from("false")),
            ],
            None,
            arr.timeout_ms,
        )
        .await
    {
        Ok(_) | Err(ArrError::Http { status: 404, .. }) => Ok(()),
        Err(e) => Err(e),
    }
}

/// A movie or episode file an Arr manages.
#[derive(Debug)]
struct ArrFile {
    id: i64,
    /// Without its folders; empty when the Arr doesn't say.
    name: String,
    size: i64,
}

impl ArrFile {
    /// Whether two servers mean one file on disk. Each may see it under a
    /// path of its own, so only its name and size can tell; without a size
    /// the name alone says too little. Case is ignored, as for `folders`.
    fn same(&self, other: &Self) -> bool {
        self.size > 0
            && self.size == other.size
            && !self.name.is_empty()
            && self.name.to_lowercase() == other.name.to_lowercase()
    }
}

/// A title in the library of an Arr.
#[derive(Debug)]
struct ArrTitle {
    id: i64,
    path: Vec<String>,
    files: Vec<ArrFile>,
}

/// The folders of a path an Arr gave, to compare it with another's.
///
/// Slashes are taken either way round and case is ignored: on some disks
/// two spellings are one file, and refusing to delete is the safe error.
fn folders(path: Option<&str>) -> Vec<String> {
    path.unwrap_or_default()
        .split(['/', '\\'])
        .filter(|part| !matches!(*part, "" | "."))
        .map(str::to_lowercase)
        .collect()
}

/// What to call a server.
fn name_of(server: &Value) -> &str {
    button_label(server)
        .or_else(|| server.get("name").and_then(Value::as_str))
        .unwrap_or("another server")
}

/// A title on the Radarr or Sonarr servers, about to be removed from one.
struct Removal<'a> {
    ctx: &'a Ready<'a>,
    movie: bool,
    /// The TMDB id of a movie, the TVDB id of a series.
    title_id: i64,
}

impl<'a> Removal<'a> {
    async fn new(ctx: &'a Ready<'a>, media: &'a MediaRow) -> Result<Self, String> {
        let movie = media.media_type == "movie";
        let title_id = if movie {
            media.tmdb_id
        } else {
            series_tvdb(ctx, media).await?
        };
        Ok(Self {
            ctx,
            movie,
            title_id,
        })
    }

    fn arr(&self, server: &'a Value) -> ArrServer<'a> {
        ArrServer {
            client: &self.ctx.state.outbound,
            server,
            timeout_ms: timeout_ms(&self.ctx.settings),
            api_name: if self.movie { "Radarr" } else { "Sonarr" },
        }
    }

    const fn kind(&self) -> &'static str {
        if self.movie {
            "movie"
        } else {
            "series"
        }
    }

    /// Where the files of this kind of title are listed, and the field that
    /// names their title.
    const fn files_at(&self) -> (&'static str, &'static str) {
        if self.movie {
            ("/moviefile", "movieId")
        } else {
            ("/episodefile", "seriesId")
        }
    }

    /// The title as `server` has it, `None` when it isn't in its library.
    ///
    /// An answer that isn't what was asked for is an error: taken for "no
    /// files", it would let files be deleted or forgotten.
    async fn on(&self, server: &'a Value) -> Result<Option<ArrTitle>, String> {
        let arr = self.arr(server);
        let list = async |path: &str, key: &str, id: i64| match arr
            .get(path, &[(key, id.to_string())])
            .await
        {
            Ok(Value::Array(items)) => Ok(items),
            Ok(_) => Err(format!("{path} answered something other than a list")),
            Err(e) => Err(e.message()),
        };
        let int = |v: &Value, key: &str| v.get(key).and_then(Value::as_i64);
        let text = |v: &Value, key: &str| {
            v.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let key = if self.movie { "tmdbId" } else { "tvdbId" };
        let titles = list(&format!("/{}", self.kind()), key, self.title_id).await?;
        let Some(title) = titles.iter().find(|t| int(t, key) == Some(self.title_id)) else {
            return Ok(None);
        };
        let id = int(title, "id").ok_or("a title without an id")?;
        let (path, owner) = self.files_at();
        let files = list(path, owner, id)
            .await?
            .iter()
            // Should a server ignore the query, other titles' files are
            // none of ours.
            .filter(|f| int(f, owner).is_none_or(|of| of == id))
            .map(|f| {
                let path = text(f, "relativePath")
                    .or_else(|| text(f, "path"))
                    .unwrap_or_default();
                Ok(ArrFile {
                    id: int(f, "id").ok_or("a file without an id")?,
                    name: path
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or_default()
                        .to_owned(),
                    size: int(f, "size").unwrap_or(0),
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Some(ArrTitle {
            id,
            path: folders(text(title, "path").as_deref()),
            files,
        }))
    }

    /// Why the `title` of `server` can't be deleted beside the copies the
    /// `others` have.
    ///
    /// `same_folder` refuses for a server that keeps it in the same folder
    /// too.
    async fn beside(
        &self,
        server: &Value,
        title: &ArrTitle,
        others: &[&'a Value],
        same_folder: bool,
    ) -> Result<(), String> {
        let name = name_of(server);
        for &other in others {
            let other_name = name_of(other);
            let copy = match self.on(other).await {
                Ok(Some(copy)) => copy,
                Ok(None) => continue,
                Err(why) => {
                    tracing::error!(
                        "Asking {other_name} for its files of {} failed: {why}",
                        self.title_id
                    );
                    return Err(unanswered(other_name));
                }
            };
            let shared = title
                .files
                .iter()
                .find(|file| copy.files.iter().any(|theirs| file.same(theirs)));
            if let Some(file) = shared {
                return Err(format!(
                    "{name} and {other_name} both manage the file \"{}\", so removing it from one would delete it for the other too. Nothing was deleted.",
                    file.name
                ));
            }
            if same_folder && !title.path.is_empty() && copy.path.starts_with(&title.path) {
                return Err(format!("{other_name} keeps this title in the same folder as {name}, so removing it from {name} would delete that server's files too. Nothing was deleted. Give the two servers separate root folders first."));
            }
        }
        Ok(())
    }
}

/// The refusal while a server that matters can't be asked.
fn unanswered(name: &str) -> String {
    format!("{name} can't be asked which files it has for this title. Nothing was deleted. Try again once it can be reached.")
}

/// `DELETE /media/{id}/file?serviceId=`: the copy on labelled server `id`
/// goes, with nothing written to the media row or its seasons, which
/// describe the other copies.
///
/// Its files are deleted one by one, never its folder: another server may
/// keep files in there too.
async fn delete_labelled(ctx: &Ready<'_>, media: MediaRow, id: i64) -> Outcome {
    let _server = serviceslot::write_guard(&media.media_type, id).await;
    let settings = match ctx.state.settings.current().await {
        Ok(s) => s,
        Err(err) => return Outcome::forward(format!("reading settings: {err:#}")),
    };
    let fresh = Ready {
        settings,
        ..ctx.clone()
    };
    let ctx = &fresh;
    let api_name = if media.media_type == "movie" {
        "Radarr"
    } else {
        "Sonarr"
    };
    let servers = section_servers(ctx, &media);
    let Some(server) = serviceslot::labelled(servers, id) else {
        return ctx.error(
            409,
            &format!("No {api_name} server with a version name has the ID {id}"),
        );
    };
    let failed = |why: String| {
        tracing::error!(
            "Something went wrong deleting media file of {} on server {id}: {why}",
            media.id
        );
        ctx.error(500, "Failed to delete media file")
    };
    let removal = match Removal::new(ctx, &media).await {
        Ok(removal) => removal,
        Err(why) => return failed(why),
    };
    match removal.on(server).await {
        Ok(Some(title)) => {
            // Without files there is nothing two servers could share.
            if !title.files.is_empty() {
                let others: Vec<&Value> = servers
                    .iter()
                    .filter(|s| !std::ptr::eq(*s, server))
                    .collect();
                if let Err(refused) = removal.beside(server, &title, &others, false).await {
                    return ctx.error(409, &refused);
                }
            }
            if let Err(e) = delete_copy(&removal, server, &title).await {
                return failed(e.message());
            }
        }
        Ok(None) => tracing::info!("[{api_name}] Title not in library, nothing to remove"),
        Err(why) => {
            tracing::error!("Asking {} failed: {why}", name_of(server));
            return ctx.error(409, &unanswered(name_of(server)));
        }
    }
    let written = async {
        serviceslot::mark_gone(&mut Exec::Db(&ctx.state.db), media.id, id).await?;
        mediasave::complete_removed(&mediasave::lc_of(ctx), media.id, id).await
    };
    match written.await {
        Ok(()) => Ready::no_content(),
        Err(e) => failed(format!("{e:#}")),
    }
}

/// Delete the files of `title` and, once they are gone, the title itself.
/// The first file that can't be deleted ends it, so that the server still
/// knows what is left; one that is gone already is off its list next time.
async fn delete_copy(
    removal: &Removal<'_>,
    server: &Value,
    title: &ArrTitle,
) -> Result<(), ArrError> {
    let arr = removal.arr(server);
    let (files, _) = removal.files_at();
    for file in &title.files {
        let path = format!("{files}/{}", file.id);
        arr.request(Method::DELETE, &path, &[], None, arr.timeout_ms)
            .await?;
    }
    delete_title(&arr, &title.id.to_string(), removal.kind(), false).await
}

/// The Radarr or Sonarr servers, whichever `media` is for.
fn section_servers<'a>(ctx: &'a Ready<'_>, media: &MediaRow) -> &'a [Value] {
    ctx.settings
        .get(serviceslot::section(&media.media_type))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// What the labelled servers mean for removing the default or 4K copy.
enum Beside {
    /// No labelled server is configured.
    Alone,
    /// One has it, or may: the copy's own files are gone, and it with them.
    Removed,
    /// It would take files of theirs.
    Refused(String),
}

/// Remove the default or 4K copy from `server` beside the labelled servers.
/// Without one nothing is asked.
///
/// Its folder always stays when a labelled server is configured: two servers can see one
/// folder under different paths, so their paths can't rule out that the
/// other's files are in there.
async fn remove_beside(
    ctx: &Ready<'_>,
    media: &MediaRow,
    server: &Value,
) -> Result<Beside, String> {
    let labelled: Vec<&Value> = section_servers(ctx, media)
        .iter()
        .filter(|s| opted_in(s))
        .collect();
    if labelled.is_empty() {
        return Ok(Beside::Alone);
    }
    let removal = Removal::new(ctx, media).await?;
    let title = match removal.on(server).await {
        Ok(Some(title)) => title,
        Ok(None) => return Ok(Beside::Removed),
        Err(why) => {
            tracing::error!("Asking {} failed: {why}", name_of(server));
            return Ok(Beside::Refused(unanswered(name_of(server))));
        }
    };
    match removal.beside(server, &title, &labelled, true).await {
        Ok(()) => delete_copy(&removal, server, &title)
            .await
            .map(|()| Beside::Removed)
            .map_err(|e| e.message()),
        Err(refused) => Ok(Beside::Refused(refused)),
    }
}

/// `DELETE /media/{id}/file`.
fn delete_file<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.authenticated(MANAGE_REQUESTS));
        let query = ctx.req.uri.query();
        let service = try_forward!(service_query(query));
        if service.is_some() {
            try_forward!(ctx.authenticated(ADMIN));
        }
        let is4k = service.is_none() && try_forward!(is4k_query(query));
        let id = try_forward!(ctx.path_id(1));
        let Some(media) = try_forward!(load_media(ctx, id).await) else {
            return ctx.error(404, "Media not found");
        };
        if let Some(server) = service {
            return delete_labelled(ctx, media, server).await;
        }
        // Drain local named deliveries before checking peer ownership. Lock
        // in ID order so concurrent default and 4K removals cannot deadlock.
        let ids: std::collections::BTreeSet<_> = section_servers(ctx, &media)
            .iter()
            .filter(|s| opted_in(s))
            .filter_map(|s| s.get("id")?.as_i64())
            .collect();
        let mut guards = Vec::new();
        for id in ids {
            guards.push(serviceslot::write_guard(&media.media_type, id).await);
        }
        let Ok(settings) = ctx.state.settings.current().await else {
            return ctx.error(500, "Failed to check current servers");
        };
        let fresh = Ready {
            settings,
            ..ctx.clone()
        };
        if section_servers(&fresh, &media) != section_servers(ctx, &media) {
            return ctx.error(409, "Servers changed during removal. Try again.");
        }
        let movie = media.media_type == "movie";
        let Some(server) = file_server(&ctx.settings, &media, is4k) else {
            let name = format!(
                "{}{}",
                if is4k { "4K " } else { "" },
                if movie { "Radarr" } else { "Sonarr" }
            );
            tracing::info!("There is no default {name} server configured. Did you set any of your {name} servers as default?");
            return ctx.error(
                409,
                &format!("No {name} server configured to delete media files"),
            );
        };
        let beside = remove_beside(ctx, &media, &server).await;
        if let Ok(Beside::Refused(refused)) = &beside {
            return ctx.error(409, refused);
        }
        let arr = ArrServer {
            client: &ctx.state.outbound,
            server: &server,
            timeout_ms: timeout_ms(&ctx.settings),
            api_name: if movie { "Radarr" } else { "Sonarr" },
        };
        let mut edit = MediaEdit::new(media);
        let removed = match beside {
            Err(why) => Err(why),
            Ok(Beside::Alone) if movie => {
                remove_from_arr(&arr, &format!("tmdb:{}", edit.after.tmdb_id), "movie")
                    .await
                    .map_err(|e| e.message())
            }
            Ok(Beside::Alone) => remove_series(ctx, &arr, &edit.after).await,
            Ok(Beside::Removed | Beside::Refused(_)) => Ok(()),
        };
        drop(guards);
        if let Err(why) = removed {
            tracing::error!("Something went wrong deleting media file of {id}: {why}");
            return ctx.error(500, "Failed to delete media file");
        }
        for season in &mut edit.after.seasons {
            if is4k {
                season.status4k = M_DELETED;
            } else {
                season.status = M_DELETED;
            }
        }
        if is4k {
            edit.after.status4k = M_DELETED;
        } else {
            edit.after.status = M_DELETED;
        }
        mediasave::reset_service_data(&mut edit.after, Some(is4k));
        if let Err(e) = mediasave::save(&mediasave::lc_of(ctx), &mut edit).await {
            tracing::error!("Something went wrong deleting media file of {id}: {e:#}");
            return ctx.error(500, "Failed to delete media file");
        }
        Ready::no_content()
    })
}

/// A series' TVDB id, from TMDB or else its row.
async fn series_tvdb(ctx: &Ready<'_>, media: &MediaRow) -> Result<i64, String> {
    let locale = match ctx.settings.str("/main/locale") {
        "" => "en",
        other => other,
    };
    let series = ctx
        .state
        .tmdb
        .tv(media.tmdb_id, locale)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let tvdb = match series.pointer("/external_ids/tvdb_id") {
        None | Some(Value::Null) => media.tvdb_id,
        Some(v) => v.as_i64(),
    };
    tvdb.filter(|t| *t != 0)
        .ok_or_else(|| String::from("TVDB ID not found"))
}

/// The series half of `DELETE /media/{id}/file`: Sonarr's copy removed.
async fn remove_series(
    ctx: &Ready<'_>,
    arr: &ArrServer<'_>,
    media: &MediaRow,
) -> Result<(), String> {
    let tvdb = series_tvdb(ctx, media).await?;
    remove_from_arr(arr, &format!("tvdb:{tvdb}"), "series")
        .await
        .map_err(|e| e.message())
}

/// JavaScript's `value == n` for a Tautulli field.
fn loose_eq(value: Option<&Value>, n: f64) -> bool {
    match value {
        Some(Value::Number(v)) => v.as_f64() == Some(n),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                n == 0.0
            } else {
                t.parse::<f64>().ok() == Some(n)
            }
        }
        Some(Value::Bool(b)) => f64::from(u8::from(*b)) == n,
        None | Some(Value::Null | Value::Array(_) | Value::Object(_)) => false,
    }
}

/// One Tautulli `/api/v2` command's `response.data`.
async fn tautulli(ctx: &Ready<'_>, cmd: &str, rating_key: &str) -> Result<Value, String> {
    let t = |k: &str| js_string(ctx.settings.get(&format!("/tautulli/{k}"))).into_owned();
    let base = match ctx.settings.get("/tautulli/urlBase") {
        None | Some(Value::Null) => String::new(),
        other => js_string(other).into_owned(),
    };
    let scheme = if truthy(ctx.settings.get("/tautulli/useSsl")) {
        "https"
    } else {
        "http"
    };
    let mut url = format!("{scheme}://{}:{}{base}/api/v2", t("hostname"), t("port"));
    let mut params = Vec::new();
    match ctx.settings.get("/tautulli/apiKey") {
        None | Some(Value::Null) => {}
        other => params.push(("apikey", js_string(other).into_owned())),
    }
    params.push(("cmd", cmd.to_owned()));
    params.push(("rating_key", rating_key.to_owned()));
    params.push(("grouping", String::from("1")));
    for (i, (k, v)) in params.iter().enumerate() {
        url.push(if i == 0 { '?' } else { '&' });
        url.push_str(k);
        url.push('=');
        url.push_str(&crate::tmdb::axios_encode(v));
    }
    let response = ctx
        .state
        .outbound
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/json, text/plain, */*")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| crate::outbound::describe(&e))?;
    let data: Value = response
        .json()
        .await
        .map_err(|e| crate::outbound::describe(&e))?;
    data.pointer("/response/data")
        .cloned()
        .map(crate::tmdb::js_numbers)
        .ok_or_else(|| String::from("no response.data"))
}

/// `data` or `data4k` of the watch data: plays over all time, a week and
/// a month, and the users Tautulli saw watching, by Plex id.
async fn watch_block(ctx: &Ready<'_>, rating_key: &str) -> Result<Result<Value, String>, String> {
    let stats = match tautulli(ctx, "get_item_watch_time_stats", rating_key).await {
        Ok(v) => v,
        Err(e) => return Ok(Err(e)),
    };
    let watchers = match tautulli(ctx, "get_item_user_stats", rating_key).await {
        Ok(v) => v,
        Err(e) => return Ok(Err(e)),
    };
    // `.map`/`.find` on something that isn't a list, or a property read on
    // a null item, throw inside the handler's try: a 500.
    let (Value::Array(stats), Value::Array(watchers)) = (stats, watchers) else {
        return Ok(Err(String::from(
            "Tautulli answered something other than lists",
        )));
    };
    if stats.iter().chain(watchers.iter()).any(Value::is_null) {
        return Ok(Err(String::from("a null item in Tautulli's list")));
    }
    let mut plex_ids: Vec<i64> = Vec::new();
    for w in &watchers {
        let Some(id) = w.get("user_id").and_then(Value::as_i64) else {
            return Err(String::from("a Tautulli user_id that isn't an integer"));
        };
        plex_ids.push(id);
    }
    if plex_ids.is_empty() {
        plex_ids.push(-1);
    }
    let list = plex_ids
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let rows = ctx
        .state
        .db
        .rows(
            &format!(r#"SELECT CAST("user"."id" AS BIGINT) AS "id" FROM "user" "user" WHERE "user"."plexId" IN ({list})"#),
            &[],
        )
        .await
        .map_err(|e| format!("database: {e:#}"))?;
    let mut users = Vec::new();
    for row in rows {
        let Some(uid) = row.get("id").and_then(Value::as_i64) else {
            continue;
        };
        let Some((user, _)) = ctx
            .state
            .db
            .user_record(uid)
            .await
            .map_err(|e| format!("database: {e:#}"))?
        else {
            continue;
        };
        users.push(crate::user::filtered_json(&user, None, true).map_err(str::to_owned)?);
    }
    let plays = |days: f64| {
        stats
            .iter()
            .find(|s| loose_eq(s.get("query_days"), days))
            .and_then(|s| s.get("total_plays"))
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| Value::from(0))
    };
    let mut out = Map::new();
    out.insert(String::from("users"), Value::Array(users));
    out.insert(String::from("playCount"), plays(0.0));
    out.insert(String::from("playCount7Days"), plays(7.0));
    out.insert(String::from("playCount30Days"), plays(30.0));
    Ok(Ok(Value::Object(out)))
}

/// `GET /media/{id}/watch_data`: admins only.
fn watch_data<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.no_query());
        try_forward!(ctx.authenticated(ADMIN));
        if ["hostname", "port", "apiKey"]
            .iter()
            .any(|k| !truthy(ctx.settings.get(&format!("/tautulli/{k}"))))
        {
            return ctx.error(404, "Tautulli API not configured.");
        }
        let id = try_forward!(ctx.path_id(1));
        let Some(media) = try_forward!(load_media(ctx, id).await) else {
            return ctx.error(404, "Media does not exist.");
        };
        let mut out = Map::new();
        for (key, rating_key) in [("data", &media.rating_key), ("data4k", &media.rating_key4k)] {
            let Some(rating_key) = rating_key.as_deref().filter(|k| !k.is_empty()) else {
                continue;
            };
            match try_forward!(watch_block(ctx, rating_key).await) {
                Ok(block) => {
                    out.insert(key.to_owned(), block);
                }
                Err(why) => {
                    tracing::error!("Something went wrong fetching media watch data: {why}");
                    return ctx.error(500, "Failed to fetch watch data.");
                }
            }
        }
        ctx.json(&Value::Object(out))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbtx::scratch::{self, ints, PENDING_SEASON_ONE};
    use crate::fakearr::{default_copies, service_rows, FakeArr};
    use serde_json::json;

    #[test]
    fn helpers() {
        assert_eq!(is4k_query(None), Ok(false), "no query");
        assert_eq!(is4k_query(Some("is4k=true")), Ok(true), "4k");
        assert!(is4k_query(Some("is4k=1")).is_err(), "not a boolean");
        assert!(loose_eq(Some(&json!("7")), 7.0), "string 7 == 7");
        assert!(loose_eq(Some(&json!("")), 0.0), "'' == 0");
        assert!(!loose_eq(Some(&Value::Null), 0.0), "null != 0");
        assert!(loose_eq(Some(&json!(30)), 30.0), "number");
        let settings = crate::settings::Settings::from_file_value(
            json!({"sonarr": [
                {"id": 0, "isDefault": true, "is4k": false},
                {"id": 2, "isDefault": false, "is4k": false}
            ]}),
            None,
        );
        let Ok(settings) = settings else {
            return;
        };
        let media = MediaRow {
            media_type: String::from("tv"),
            service_id: Some(2),
            ..MediaRow::default()
        };
        assert_eq!(
            file_server(&settings, &media, false).and_then(|s| s.get("id").cloned()),
            Some(json!(2)),
            "the item's own server"
        );
        let on_default = MediaRow {
            media_type: String::from("tv"),
            service_id: Some(0),
            ..MediaRow::default()
        };
        assert_eq!(
            file_server(&settings, &on_default, false).and_then(|s| s.get("id").cloned()),
            Some(json!(0)),
            "stored on the default"
        );
        let unrecorded = MediaRow {
            media_type: String::from("tv"),
            ..MediaRow::default()
        };
        assert_eq!(
            file_server(&settings, &unrecorded, false).and_then(|s| s.get("id").cloned()),
            Some(json!(0)),
            "no recorded server falls back to the default"
        );
        let gone = MediaRow {
            media_type: String::from("tv"),
            service_id: Some(5),
            ..MediaRow::default()
        };
        assert_eq!(
            file_server(&settings, &gone, false),
            None,
            "a removed server is not swapped for the default"
        );
    }

    #[test]
    fn a_labelled_servers_files_are_never_the_medias() -> anyhow::Result<()> {
        let settings = crate::settings::Settings::from_file_value(
            json!({"radarr": [
                {"id": 0, "isDefault": true, "is4k": false},
                {"id": 1, "isDefault": false, "is4k": false, "buttonLabel": "Dub"},
                {"id": 2, "isDefault": false, "is4k": false}
            ]}),
            None,
        )?;
        let id = |service_id: Option<i64>| {
            let media = MediaRow {
                media_type: String::from("movie"),
                service_id,
                ..MediaRow::default()
            };
            file_server(&settings, &media, false).and_then(|s| s.get("id").cloned())
        };
        assert_eq!(id(Some(1)), None, "a stale id: no server, not the dub");
        assert_eq!(id(Some(2)), Some(json!(2)), "an ordinary second server");
        assert_eq!(id(None), Some(json!(0)), "the default");
        Ok(())
    }

    #[test]
    fn files_on_server_zero_stay_on_server_zero() {
        let settings = crate::settings::Settings::from_file_value(
            json!({
                "radarr": [
                    {"id": 0, "isDefault": false, "is4k": false},
                    {"id": 1, "isDefault": true, "is4k": false},
                    {"id": 2, "isDefault": false, "is4k": true},
                    {"id": 3, "isDefault": true, "is4k": true}
                ],
                "sonarr": [
                    {"id": 0, "isDefault": false, "is4k": true},
                    {"id": 1, "isDefault": true, "is4k": true},
                    {"id": 2, "isDefault": false, "is4k": false},
                    {"id": 3, "isDefault": true, "is4k": false}
                ]
            }),
            None,
        );
        let Ok(settings) = settings else {
            return;
        };
        let movie = MediaRow {
            media_type: String::from("movie"),
            service_id: Some(0),
            service_id4k: Some(2),
            ..MediaRow::default()
        };
        let series = MediaRow {
            media_type: String::from("tv"),
            service_id: Some(2),
            service_id4k: Some(0),
            ..MediaRow::default()
        };
        let id = |media: &MediaRow, is4k: bool| {
            file_server(&settings, media, is4k).and_then(|s| s.get("id").cloned())
        };
        assert_eq!(id(&movie, false), Some(json!(0)), "movie, standard");
        assert_eq!(id(&movie, true), Some(json!(2)), "movie, 4K");
        assert_eq!(id(&series, false), Some(json!(2)), "series, standard");
        assert_eq!(id(&series, true), Some(json!(0)), "series, 4K");
    }

    #[tokio::test]
    async fn a_failed_media_delete_keeps_its_seasons() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("mediawrite").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[r#"CREATE TRIGGER "refuse_media" BEFORE DELETE ON "media" BEGIN SELECT RAISE(ABORT, 'media delete refused'); END"#],
        )
        .await?;
        assert!(remove_media(db, 1).await.is_err(), "the media delete fails");
        let seasons = r#"SELECT "seasonNumber" FROM "season" WHERE "mediaId" = 1"#;
        assert_eq!(
            ints(db, seasons).await?,
            [1],
            "the season delete rolled back"
        );

        scratch::run(db, &[r#"DROP TRIGGER "refuse_media""#]).await?;
        remove_media(db, 1).await?;
        assert!(ints(db, seasons).await?.is_empty(), "removed together");
        Ok(())
    }

    /// TMDB ids of these tests alone, and the show's TVDB id.
    const FILM: i64 = 9_930_001;
    const SHOW: i64 = 9_930_002;
    const TVDB: i64 = 9_930_102;

    /// A movie (media 1) and a series (media 2) with both copies, on a
    /// default server (0) and a labelled one (1), a request of each kind for
    /// each, and one that failed for the labelled server.
    async fn two_copies(
        tag: &str,
    ) -> anyhow::Result<(
        scratch::Scratch,
        FakeArr,
        FakeArr,
        crate::routes::testkit::Kit,
    )> {
        let seasons = json!([{ "season_number": 1, "episode_count": 10 }]);
        for (kind, id, title) in [
            (
                "movie",
                FILM,
                json!({ "id": FILM, "title": "Film", "release_date": "1999-10-15" }),
            ),
            (
                "tv",
                SHOW,
                json!({
                    "id": SHOW, "name": "Show", "first_air_date": "2011-04-17",
                    "external_ids": { "tvdb_id": TVDB }, "seasons": seasons,
                }),
            ),
        ] {
            crate::tmdb::remember_title_for_tests(kind, id, "en", title);
        }
        let scratch = scratch::sqlite(tag).await?;
        let db = &scratch.db;
        let media = format!(
            r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "tvdbId", "status", "serviceId", "externalServiceId", "jellyfinMediaId", "updatedAt") VALUES
                (1, 'movie', {FILM}, NULL, 5, 0, 11, 'jf-film', '2020-01-01 00:00:00'),
                (2, 'tv', {SHOW}, {TVDB}, 5, 0, 12, 'jf-show', '2020-01-01 00:00:00')"#
        );
        scratch::run(
            db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (1, 'owner@example.test', '', 2)"#,
                &media,
                r#"INSERT INTO "season" ("seasonNumber", "status", "mediaId", "updatedAt") VALUES (1, 5, 2, '2020-01-01 00:00:00')"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "isServiceRequest", "serverId") VALUES
                    (1, 2, 'movie', 1, 1, false, 0), (2, 2, 'movie', 1, 1, true, 1), (3, 4, 'movie', 1, 1, true, 1),
                    (4, 2, 'tv', 2, 1, false, 0), (5, 2, 'tv', 2, 1, true, 1), (6, 1, 'tv', 2, 1, true, 1)"#,
                r#"INSERT INTO "season_request" ("seasonNumber", "status", "requestId") VALUES (1, 2, 4), (1, 2, 5), (1, 1, 6)"#,
                r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status", "externalServiceId", "seasonStatuses") VALUES (1, 1, 5, 21, NULL), (2, 1, 5, 22, '{"1":5}')"#,
            ],
        )
        .await?;
        let library = |first: i64, root: &str| {
            vec![
                json!({ "id": first, "tmdbId": FILM, "path": format!("{root}/Film"), "hasFile": true }),
                json!({ "id": first + 1, "tvdbId": TVDB, "path": format!("{root}/Show") }),
            ]
        };
        let original = FakeArr::start(library(11, "/uhd")).await?;
        original.set_files(files(11, "uhd", 4_000));
        let dub = FakeArr::start(library(21, "/dub")).await?;
        dub.set_files(files(21, "dub", 1_000));
        let servers = json!([original.entry(0, None), dub.entry(1, Some("Dub"))]);
        let kit = crate::routes::testkit::Kit::new(
            tag,
            db.clone(),
            json!({ "radarr": servers, "sonarr": servers }),
        )?;
        kit.state
            .settings
            .update(|doc| *doc = kit.settings.data().clone())
            .await?;
        Ok((scratch, original, dub, kit))
    }

    /// The files of the film `first` and of the two episodes of the show
    /// after it, named after their `release` and of about this `size`.
    fn files(first: i64, release: &str, size: i64) -> Vec<Value> {
        let show = first + 1;
        vec![
            json!({ "id": first * 100, "movieId": first, "relativePath": format!("Film.{release}.mkv"), "size": size }),
            json!({ "id": show * 100, "seriesId": show, "relativePath": format!("Season 01/S01E01.{release}.mkv"), "size": size + 1 }),
            json!({ "id": show * 100 + 1, "seriesId": show, "relativePath": format!("Season 01/S01E02.{release}.mkv"), "size": size + 2 }),
        ]
    }

    /// A server's settings `entry` with another value for `key`.
    fn with(mut entry: Value, key: &str, value: bool) -> Value {
        if let Some(entry) = entry.as_object_mut() {
            entry.insert(key.to_owned(), Value::Bool(value));
        }
        entry
    }

    /// Set the Radarr and Sonarr servers to these.
    async fn serve(kit: &mut crate::routes::testkit::Kit, servers: &[Value]) -> anyhow::Result<()> {
        kit.settings = std::sync::Arc::new(crate::settings::Settings::from_file_value(
            json!({ "radarr": servers, "sonarr": servers }),
            None,
        )?);
        kit.state
            .settings
            .update(|doc| *doc = kit.settings.data().clone())
            .await?;
        Ok(())
    }

    /// The status of a removal and the message it came with.
    async fn removal(
        kit: &crate::routes::testkit::Kit,
        media: i64,
        query: &str,
    ) -> anyhow::Result<(u16, String)> {
        let uri = format!("/api/v1/media/{media}/file{query}");
        let user = Some((1, ADMIN));
        let (status, body) = kit
            .call(delete_file, (Method::DELETE, &uri), user, None)
            .await?;
        let message = body.get("message").and_then(Value::as_str);
        Ok((status, message.unwrap_or_default().to_owned()))
    }

    async fn delete_files(
        kit: &crate::routes::testkit::Kit,
        media: i64,
        query: &str,
    ) -> anyhow::Result<u16> {
        Ok(removal(kit, media, query).await?.0)
    }

    const REQUESTS: &str = r#"SELECT "status" FROM "media_request" ORDER BY "id""#;

    #[tokio::test]
    async fn only_admins_can_remove_currently_configured_named_copies() -> anyhow::Result<()> {
        let (_scratch, _, dub, kit) = two_copies("mediawrite-stale").await?;
        let uri = "/api/v1/media/1/file?serviceId=1";
        let (status, _) = kit
            .call(
                delete_file,
                (Method::DELETE, uri),
                Some((1, MANAGE_REQUESTS)),
                None,
            )
            .await?;
        assert_eq!(status, 403);
        kit.state
            .settings
            .update(|doc| {
                if let Some(list) = doc.get_mut("radarr").and_then(Value::as_array_mut) {
                    list.truncate(1);
                }
            })
            .await?;
        assert_eq!(delete_files(&kit, 1, "?serviceId=1").await?, 409);
        assert!(dub.writes().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn a_dub_is_removed_from_its_server_alone() -> anyhow::Result<()> {
        let (scratch, original, dub, kit) = two_copies("mediawrite-dub").await?;
        let db = &scratch.db;
        let before = default_copies(db).await?;
        // `is4k` doesn't matter beside `serviceId`.
        for (media, query) in [(1, "?serviceId=1"), (2, "?is4k=false&serviceId=1")] {
            assert_eq!(delete_files(&kit, media, query).await?, 204, "{query}");
        }
        assert_eq!(
            dub.writes(),
            [
                "DELETE /moviefile/2100",
                "DELETE /movie/21?deleteFiles=false&addImportExclusion=false",
                "DELETE /episodefile/2200",
                "DELETE /episodefile/2201",
                "DELETE /series/22?deleteFiles=false&addImportExclusion=false"
            ],
            "the labelled server's own files, then its titles; never a folder"
        );
        assert!(original.writes().is_empty(), "nothing on the default one");
        assert_eq!(
            default_copies(db).await?,
            before,
            "the originals are untouched"
        );
        assert_eq!(service_rows(db).await?, ["1:1=7", "2:1=7"], "both deleted");
        assert_eq!(
            ints(db, REQUESTS).await?,
            [2, 5, 5, 2, 5, 1],
            "its approved and failed requests are done, a pending one can still be approved"
        );
        assert_eq!(
            ints(
                db,
                r#"SELECT "status" FROM "season_request" ORDER BY "requestId""#
            )
            .await?,
            [2, 5, 1],
            "their seasons too"
        );
        // Again: it has nothing any more, which is fine.
        assert_eq!(delete_files(&kit, 1, "?serviceId=1").await?, 204, "again");
        assert_eq!(dub.writes().len(), 5, "nothing left to delete");
        Ok(())
    }

    #[tokio::test]
    async fn the_original_is_removed_from_the_default_server_alone() -> anyhow::Result<()> {
        let (scratch, original, dub, kit) = two_copies("mediawrite-original").await?;
        let db = &scratch.db;
        let before = service_rows(db).await?;
        for (media, query) in [(1, ""), (2, "?is4k=false")] {
            assert_eq!(delete_files(&kit, media, query).await?, 204, "{query}");
        }
        assert_eq!(
            original.writes(),
            [
                "DELETE /moviefile/1100",
                "DELETE /movie/11?deleteFiles=false&addImportExclusion=false",
                "DELETE /episodefile/1200",
                "DELETE /episodefile/1201",
                "DELETE /series/12?deleteFiles=false&addImportExclusion=false"
            ],
            "the default server's own files: the dub may be in the same folder"
        );
        assert!(dub.writes().is_empty(), "nothing on the labelled one");
        assert_eq!(service_rows(db).await?, before, "the dubs are still there");
        assert_eq!(
            ints(
                db,
                r#"SELECT "status" FROM "media" UNION ALL SELECT "status" FROM "season""#
            )
            .await?,
            [7, 7, 7],
            "the originals are deleted"
        );
        assert_eq!(
            ints(db, REQUESTS).await?,
            [5, 2, 4, 5, 2, 1],
            "only the requests for them are done"
        );
        Ok(())
    }

    #[tokio::test]
    async fn no_other_server_can_be_named() -> anyhow::Result<()> {
        let (scratch, original, dub, kit) = two_copies("mediawrite-refused").await?;
        let db = &scratch.db;
        let before = (default_copies(db).await?, service_rows(db).await?);
        for media in [1, 2] {
            for (query, status) in [
                ("?serviceId=0", 409),
                ("?serviceId=7", 409),
                ("?serviceId=-1", 409),
                ("?serviceId=x", 400),
                ("?serviceId=", 400),
                ("?serviceId", 400),
                ("?serviceId=1.0", 400),
                ("?serviceId=1&serviceId=0", 400),
                ("?serviceId=1&other=1", 400),
                ("?service%49d=1", 400),
            ] {
                assert_eq!(delete_files(&kit, media, query).await?, status, "{query}");
            }
        }
        assert!(
            original.calls().is_empty(),
            "the default server isn't asked"
        );
        assert!(dub.calls().is_empty(), "nor the labelled one");
        assert_eq!(
            (default_copies(db).await?, service_rows(db).await?),
            before,
            "nothing changed"
        );
        Ok(())
    }

    #[tokio::test]
    async fn without_a_labelled_server_a_removal_is_as_ever() -> anyhow::Result<()> {
        let (_scratch, original, dub, mut kit) = two_copies("mediawrite-plain").await?;
        serve(&mut kit, &[original.entry(0, None), dub.entry(1, None)]).await?;
        assert_eq!(delete_files(&kit, 1, "?is4k=false").await?, 204, "removed");
        let calls: Vec<String> = original
            .calls()
            .into_iter()
            .map(|(method, path, _)| format!("{method} {path}"))
            .collect();
        assert_eq!(
            calls,
            [
                format!("GET /movie/lookup?term=tmdb:{FILM}"),
                String::from("DELETE /movie/11?deleteFiles=true&addImportExclusion=false")
            ],
            "the same two calls"
        );
        assert!(dub.calls().is_empty(), "the other server isn't asked");
        Ok(())
    }

    #[tokio::test]
    async fn a_file_two_servers_manage_is_kept() -> anyhow::Result<()> {
        let (scratch, original, dub, mut kit) = two_copies("mediawrite-shared").await?;
        let db = &scratch.db;
        let before = (default_copies(db).await?, service_rows(db).await?);
        let third = FakeArr::start(Vec::new()).await?;
        third.set_titles(vec![
            json!({ "id": 31, "tmdbId": FILM, "path": "/films/Film" }),
            json!({ "id": 32, "tvdbId": TVDB, "path": "/shows/Show" }),
        ]);
        // Mounted elsewhere, so under another path, and a single episode.
        let shared = |id: i64| {
            vec![
                json!({ "id": 901, "movieId": id, "path": "D:\\Films\\Film.dub.mkv", "size": 1_000 }),
                json!({ "id": 902, "seriesId": id + 1, "relativePath": "S1/S01E02.dub.mkv", "size": 1_002 }),
            ]
        };
        for (label, scans) in [(None, true), (Some("Other dub"), true), (None, false)] {
            let entry = with(third.entry(2, label), "syncEnabled", scans);
            serve(
                &mut kit,
                &[original.entry(0, None), dub.entry(1, Some("Dub")), entry],
            )
            .await?;
            third.set_files(shared(31));
            for (media, file) in [(1, "Film.dub.mkv"), (2, "S01E02.dub.mkv")] {
                let (status, message) = removal(&kit, media, "?serviceId=1").await?;
                assert_eq!(status, 409, "{label:?}, media {media}: {message}");
                let name = label.unwrap_or("Server 2");
                assert!(
                    message.contains(name) && message.contains(file),
                    "names the server and the file: {message}"
                );
            }
        }
        third.set_files(Vec::new());
        original.set_files(shared(11));
        for media in [1, 2] {
            let (status, message) = removal(&kit, media, "?serviceId=1").await?;
            assert_eq!(status, 409, "the default server's, media {media}");
            assert!(message.contains("Server 0"), "named: {message}");
        }
        for server in [&original, &dub, &third] {
            assert!(server.writes().is_empty(), "nothing was deleted");
        }
        assert_eq!(
            (default_copies(db).await?, service_rows(db).await?),
            before,
            "nothing changed"
        );
        Ok(())
    }

    /// Only the files can tell: a path means something inside its own
    /// container alone, and a name without a size nothing at all.
    #[tokio::test]
    async fn the_same_path_isnt_the_same_file() -> anyhow::Result<()> {
        let (scratch, original, dub, kit) = two_copies("mediawrite-path").await?;
        let db = &scratch.db;
        let before = default_copies(db).await?;
        original.set_titles(vec![
            json!({ "id": 11, "tmdbId": FILM, "path": "/dub/Film" }),
            json!({ "id": 12, "tvdbId": TVDB, "path": "/dub/Show" }),
        ]);
        let mut of_original = files(11, "dub", 4_000);
        of_original.push(json!({ "id": 7, "movieId": 11, "relativePath": "extra.mkv", "size": 0 }));
        original.set_files(of_original);
        let mut of_dub = files(21, "dub", 1_000);
        of_dub.push(json!({ "id": 8, "movieId": 21, "relativePath": "extra.mkv", "size": 0 }));
        dub.set_files(of_dub);
        for media in [1, 2] {
            assert_eq!(
                delete_files(&kit, media, "?serviceId=1").await?,
                204,
                "files of another size, media {media}"
            );
        }
        assert!(dub.files().is_empty(), "all of the labelled server's");
        assert!(original.writes().is_empty(), "and only those");
        assert_eq!(default_copies(db).await?, before, "the originals stay");
        Ok(())
    }

    #[tokio::test]
    async fn a_file_that_cant_be_deleted_keeps_the_title() -> anyhow::Result<()> {
        let (scratch, original, dub, kit) = two_copies("mediawrite-stuck").await?;
        let db = &scratch.db;
        let before = (default_copies(db).await?, service_rows(db).await?);
        dub.fail("/moviefile/2100");
        dub.fail("/episodefile/2200");
        for media in [1, 2] {
            assert_eq!(
                delete_files(&kit, media, "?serviceId=1").await?,
                500,
                "media {media}"
            );
        }
        assert_eq!(
            dub.writes(),
            ["DELETE /moviefile/2100", "DELETE /episodefile/2200"],
            "it stopped there"
        );
        assert_eq!(
            (default_copies(db).await?, service_rows(db).await?),
            before,
            "nothing changed"
        );
        dub.recover();
        dub.fail("/moviefile?");
        assert_eq!(
            delete_files(&kit, 1, "?serviceId=1").await?,
            409,
            "without its list of files nothing is deleted either"
        );
        assert_eq!(dub.writes().len(), 2, "not even the title");
        dub.recover();
        for media in [1, 2] {
            assert_eq!(delete_files(&kit, media, "?serviceId=1").await?, 204);
        }
        assert!(dub.files().is_empty(), "the second try finished it");
        assert!(original.writes().is_empty(), "the originals stay");
        Ok(())
    }

    #[tokio::test]
    async fn a_dub_without_files_is_only_taken_off_its_server() -> anyhow::Result<()> {
        let (_scratch, original, dub, kit) = two_copies("mediawrite-empty").await?;
        dub.set_files(Vec::new());
        for media in [1, 2] {
            assert_eq!(delete_files(&kit, media, "?serviceId=1").await?, 204);
        }
        assert_eq!(
            dub.writes(),
            [
                "DELETE /movie/21?deleteFiles=false&addImportExclusion=false",
                "DELETE /series/22?deleteFiles=false&addImportExclusion=false"
            ],
            "the titles alone"
        );
        assert!(original.writes().is_empty(), "the originals stay");
        Ok(())
    }

    #[tokio::test]
    async fn the_original_stays_while_a_dub_shares_its_files() -> anyhow::Result<()> {
        let (scratch, original, dub, mut kit) = two_copies("mediawrite-original-shared").await?;
        let db = &scratch.db;
        let before = (default_copies(db).await?, service_rows(db).await?);
        let refused = async |why: &str| -> anyhow::Result<()> {
            for media in [1, 2] {
                let (status, message) = removal(&kit, media, "?is4k=false").await?;
                assert_eq!(status, 409, "{why}, media {media}: {message}");
                assert!(message.contains("Dub"), "named: {message}");
            }
            Ok(())
        };
        dub.set_files(files(21, "uhd", 4_000));
        refused("the same files").await?;
        dub.set_files(files(21, "dub", 1_000));
        for (root, end) in [("/uhd", ""), ("/uhd/", "/"), ("/UHD", ""), ("/uhd", "/Dub")] {
            dub.set_titles(vec![
                json!({ "id": 21, "tmdbId": FILM, "path": format!("{root}/Film{end}") }),
                json!({ "id": 22, "tvdbId": TVDB, "path": format!("{root}/Show{end}") }),
            ]);
            refused("its folder").await?;
        }
        for server in [&original, &dub] {
            assert!(server.writes().is_empty(), "nothing was deleted");
        }
        assert_eq!(
            (default_copies(db).await?, service_rows(db).await?),
            before,
            "nothing changed"
        );

        // The 4K copy is no different.
        let uhd = with(original.entry(3, None), "is4k", true);
        let uhd = with(uhd, "isDefault", true);
        serve(&mut kit, &[uhd, dub.entry(1, Some("Dub"))]).await?;
        assert_eq!(delete_files(&kit, 1, "?is4k=true").await?, 409, "in 4K");

        // A name that only starts the same is another folder.
        dub.set_titles(vec![
            json!({ "id": 21, "tmdbId": FILM, "path": "/uhd/Film 2" }),
        ]);
        assert_eq!(delete_files(&kit, 1, "?is4k=true").await?, 204, "its own");
        Ok(())
    }

    #[tokio::test]
    async fn all_servers_must_answer_before_deleting_files() -> anyhow::Result<()> {
        let (scratch, original, dub, mut kit) = two_copies("mediawrite-down").await?;
        let db = &scratch.db;
        let down = FakeArr::start(Vec::new()).await?;
        down.fail("/");
        let before = (default_copies(db).await?, service_rows(db).await?);
        let refused = async |kit: &crate::routes::testkit::Kit,
                             query: &str,
                             name: &str|
               -> anyhow::Result<()> {
            for media in [1, 2] {
                let (status, message) = removal(kit, media, query).await?;
                assert_eq!(status, 409, "{name}, media {media}: {message}");
                assert!(message.contains(name), "{name} is named: {message}");
            }
            Ok(())
        };
        serve(&mut kit, &[down.entry(0, None), dub.entry(1, Some("Dub"))]).await?;
        refused(&kit, "?serviceId=1", "Server 0").await?;
        refused(&kit, "", "Server 0").await?;
        serve(
            &mut kit,
            &[
                original.entry(0, None),
                dub.entry(1, Some("Dub")),
                down.entry(2, None),
            ],
        )
        .await?;
        for column in ["serviceId", "serviceId4k"] {
            db.execute(&format!(r#"UPDATE "media" SET "{column}" = 2"#), &[])
                .await?;
            refused(&kit, "?serviceId=1", "Server 2").await?;
            db.execute(
                r#"UPDATE "media" SET "serviceId" = 0, "serviceId4k" = NULL"#,
                &[],
            )
            .await?;
        }
        for server in [&original, &dub, &down] {
            assert!(server.writes().is_empty(), "nothing was deleted");
        }
        assert_eq!(
            (default_copies(db).await?, service_rows(db).await?),
            before,
            "nothing changed"
        );

        serve(
            &mut kit,
            &[
                original.entry(0, None),
                dub.entry(1, Some("Dub")),
                down.entry(2, Some("Other dub")),
                with(down.entry(3, None), "syncEnabled", false),
            ],
        )
        .await?;
        for query in ["?serviceId=1", ""] {
            refused(&kit, query, "Other dub").await?;
        }
        assert!(dub.writes().is_empty() && original.writes().is_empty());
        Ok(())
    }

    /// What a labelled server is known to have goes with the folder of the
    /// original, or with a file it shares.
    #[tokio::test]
    async fn a_server_known_to_have_the_title_has_to_answer() -> anyhow::Result<()> {
        let (scratch, original, dub, mut kit) = two_copies("mediawrite-down-known").await?;
        let db = &scratch.db;
        let down = FakeArr::start(Vec::new()).await?;
        down.fail("/");
        serve(
            &mut kit,
            &[
                original.entry(0, None),
                dub.entry(1, Some("Dub")),
                down.entry(2, Some("Other dub")),
            ],
        )
        .await?;
        scratch::run(
            db,
            &[r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status") VALUES (1, 2, 5), (2, 2, 5)"#],
        )
        .await?;
        let status = async |status: i64| {
            db.execute(
                &format!(
                    r#"UPDATE "media_service_status" SET "status" = {status} WHERE "serviceId" = 2"#
                ),
                &[],
            )
            .await
        };
        for there in [1, 3, 4, 5, 7] {
            status(there).await?;
            for query in ["", "?serviceId=1"] {
                for media in [1, 2] {
                    let (code, message) = removal(&kit, media, query).await?;
                    assert_eq!(code, 409, "{there}, {query}, media {media}: {message}");
                    assert!(message.contains("Other dub"), "named: {message}");
                }
            }
        }
        for server in [&original, &dub] {
            assert!(server.writes().is_empty(), "nothing was deleted");
        }
        Ok(())
    }

    /// Two containers can mount one disk under paths of their own.
    #[tokio::test]
    async fn a_named_peer_always_prevents_folder_deletion() -> anyhow::Result<()> {
        let (_scratch, original, dub, kit) = two_copies("mediawrite-mounts").await?;
        let titles = |first: i64, root: &str| {
            vec![
                json!({ "id": first, "tmdbId": FILM, "path": format!("{root}/Film (2020)") }),
                json!({ "id": first + 1, "tvdbId": TVDB, "path": format!("{root}/Show") }),
            ]
        };
        original.set_titles(titles(11, "/movies"));
        dub.set_titles(titles(21, "/data/movies"));
        assert_eq!(delete_files(&kit, 1, "?is4k=false").await?, 204, "removed");
        assert_eq!(
            original.writes(),
            [
                "DELETE /moviefile/1100",
                "DELETE /movie/11?deleteFiles=false&addImportExclusion=false"
            ],
            "its own file, not the folder"
        );
        original.clear();

        // A peer could adopt the title after the lookup.
        dub.set_titles(Vec::new());
        assert_eq!(delete_files(&kit, 2, "?is4k=false").await?, 204, "removed");
        assert_eq!(
            original.writes(),
            [
                "DELETE /episodefile/1200",
                "DELETE /episodefile/1201",
                "DELETE /series/12?deleteFiles=false&addImportExclusion=false"
            ],
            "even when the peer did not report the title"
        );
        assert!(dub.writes().is_empty(), "nothing on the labelled one");
        Ok(())
    }
}
