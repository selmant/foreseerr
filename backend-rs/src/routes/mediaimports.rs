//! `server/routes/mediaServarr.ts`, second half: manual import of
//! completed downloads Radarr or Sonarr flagged with a warning, and the
//! status of the import command (which resolves a linked intervention).

use axum::http::Method;
use serde_json::{Map, Value};

use super::arrcall::{ArrError, ArrServer};
use super::interventions;
use super::mediaservarr::{
    answer, body, body_flag, body_text, chain, or_empty_list, put, query, query_is4k, query_value,
    redeem, resolve, Context, Fail, Native, Step,
};
use super::mediawrite::MANAGE_REQUESTS;
use super::servarrtokens;
use super::{Outcome, Ready};
use crate::media::js_string;
use crate::settings::public::truthy;

/// What a handler would throw on a shape it can't read; its exact text
/// is the JavaScript engine's, so this one only describes it.
fn shape_error(what: &str) -> Fail {
    Fail::Status(502, format!("Unexpected {what} from Servarr."))
}

/// `x?.toLowerCase()`: `Ok(None)` for null or undefined, `Err` where the
/// call would throw.
fn lower(v: Option<&Value>) -> Result<Option<String>, ()> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.to_lowercase())),
        Some(_) => Err(()),
    }
}

/// `isInteractiveImportQueueItem(item)`; `None` where it would throw.
fn interactive(item: &Value) -> Option<bool> {
    if item.is_null() {
        return None;
    }
    if lower(item.get("status")).ok()?.as_deref() != Some("completed") {
        return Some(false);
    }
    if lower(item.get("trackedDownloadStatus")).ok()?.as_deref() != Some("warning") {
        return Some(false);
    }
    Some(truthy(item.get("downloadId")) && truthy(item.get("outputPath")))
}

/// `importSourceFor(item)`. A Sonarr 5 download Sonarr refused to import
/// because it holds several seasons (builds before 5.0.0.2941) is marked
/// `multiSeason`: its files are imported only to episodes the user picked.
fn source_for(item: &Value) -> Value {
    let mut out = Map::new();
    out.insert(String::from("kind"), Value::from("queue"));
    put(&mut out, "label", item.get("title").cloned());
    put(&mut out, "folder", item.get("outputPath").cloned());
    put(&mut out, "downloadId", item.get("downloadId").cloned());
    if crate::sonarrv5::queue_item_multi_season(item) {
        out.insert(String::from("multiSeason"), Value::Bool(true));
    }
    Value::Object(out)
}

/// Sonarr's and Radarr's `FileExtensions.DangerousExtensions`.
const DANGEROUS_EXTENSIONS: &[&str] = &["arj", "lnk", "lzh", "ps1", "scr", "vbs", "zipx"];
/// Sonarr's and Radarr's `FileExtensions.ExecutableExtensions`.
const EXECUTABLE_EXTENSIONS: &[&str] = &["bat", "cmd", "exe", "sh"];
/// Sonarr's `MediaFileExtensions.Extensions`, plus Radarr's Matroska 3D
/// `mk3d`: the only files Foreseerr imports. For a download of a single
/// file the Arr offers that file whatever its type.
const MEDIA_EXTENSIONS: &[&str] = &[
    "webm", "m4v", "3gp", "nsv", "ty", "strm", "rm", "rmvb", "m3u", "ifo", "mov", "qt", "divx",
    "xvid", "bivx", "nrg", "pva", "wmv", "asf", "asx", "ogm", "ogv", "m2v", "avi", "bin", "dat",
    "dvr-ms", "mpg", "mpeg", "mp4", "avc", "vp3", "svq3", "nuv", "viv", "dv", "fli", "flv", "wpl",
    "img", "iso", "vob", "mkv", "mk3d", "ts", "wtv", "m2ts",
];
/// Why a candidate is unsafe; the first three are Sonarr 5's rejection
/// codes.
const DANGEROUS_FILE: &str = "dangerousFile";
const EXECUTABLE_FILE: &str = "executableFile";
const USER_REJECTED_EXTENSION: &str = "userRejectedExtension";
const UNSUPPORTED_EXTENSION: &str = "unsupportedExtension";

/// The extension of the last segment of a path, lower-cased, without the
/// dot (`Path.GetExtension`, for `/` and `\` separators alike).
fn extension(path: &str) -> Option<String> {
    let name = path.rsplit(['/', '\\']).next()?;
    name.rsplit_once('.').map(|(_, ext)| ext.to_lowercase())
}

/// Why a candidate must never be imported, even with its warnings
/// acknowledged: a file the Arr cautions against (potentially dangerous,
/// executable, or of a type the user rejected: typed on Sonarr 5, by a
/// message starting with "Caution:" on both Sonarr 4 and 5), or one whose
/// own name isn't a video file's (`x.mkv.exe` included). A candidate
/// without a name to check isn't safe either.
fn unsafe_kind(candidate: &Value) -> Option<&'static str> {
    let rejections = candidate.get("rejections").and_then(Value::as_array);
    for rejection in rejections.into_iter().flatten() {
        let code = rejection.get("code").and_then(Value::as_str);
        let text = rejection
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("");
        let caution = text.starts_with("Caution:");
        if code == Some(USER_REJECTED_EXTENSION)
            || (caution && text.contains("user defined rejected extension"))
        {
            return Some(USER_REJECTED_EXTENSION);
        }
        if code == Some(EXECUTABLE_FILE) || text.starts_with("Caution: Found executable") {
            return Some(EXECUTABLE_FILE);
        }
        if code == Some(DANGEROUS_FILE) || caution {
            return Some(DANGEROUS_FILE);
        }
    }
    let mut named = false;
    for key in ["path", "relativePath"] {
        let Some(name) = candidate.get(key).and_then(Value::as_str) else {
            continue;
        };
        named = true;
        let ext = extension(name).unwrap_or_default();
        if DANGEROUS_EXTENSIONS.contains(&ext.as_str()) {
            return Some(DANGEROUS_FILE);
        }
        if EXECUTABLE_EXTENSIONS.contains(&ext.as_str()) {
            return Some(EXECUTABLE_FILE);
        }
        if !MEDIA_EXTENSIONS.contains(&ext.as_str()) {
            return Some(UNSUPPORTED_EXTENSION);
        }
    }
    (!named).then_some(UNSUPPORTED_EXTENSION)
}

/// Refuses a candidate `unsafe_kind` flags.
fn refuse_unsafe(candidate: &Value) -> Step<()> {
    if unsafe_kind(candidate).is_some() {
        return Err(Fail::Status(
            409,
            String::from(
                "Foreseerr imports only video files, never one flagged as potentially dangerous or executable.",
            ),
        ));
    }
    Ok(())
}

/// Whether a candidate comes from a multi-season download Sonarr refused
/// to import, or Sonarr can't tell which season of a multi-season pack the
/// file belongs to (`multiSeason` on the file, from 5.0.0.2941), so it may
/// only be imported to the episodes the user picked for it.
fn multi_season(candidate: &Value, source: &Value) -> bool {
    truthy(source.get("multiSeason"))
        || candidate
            .get("rejections")
            .and_then(Value::as_array)
            .is_some_and(|list| {
                list.iter().any(|r| {
                    r.get("code").and_then(Value::as_str) == Some(crate::sonarrv5::MULTI_SEASON)
                })
            })
}

/// `getImportQueue(context)`: the queue details of the mapped title.
async fn import_queue(c: &Context, arr: &ArrServer<'_>) -> Result<Value, ArrError> {
    let key = if c.radarr { "movieId" } else { "seriesId" };
    arr.get("/queue/details", &[(key, c.external_id.to_string())])
        .await
}

/// The first 20 downloads awaiting manual import, for the read routes.
async fn current_sources(c: &Context, arr: &ArrServer<'_>) -> Step<Vec<Value>> {
    let queue = import_queue(c, arr).await?;
    let Value::Array(list) = &queue else {
        return Err(shape_error("queue details"));
    };
    let mut sources = Vec::new();
    for item in list {
        match interactive(item) {
            Some(true) => sources.push(source_for(item)),
            Some(false) => {}
            None => return Err(shape_error("queue item")),
        }
    }
    sources.truncate(20);
    Ok(sources)
}

/// `assertCurrentImportSource`: the download must still be in the queue
/// and still need manual import.
async fn assert_current(c: &Context, arr: &ArrServer<'_>, source: &Value) -> Step<()> {
    let queue = import_queue(c, arr).await?;
    let list = queue
        .as_array()
        .ok_or_else(|| shape_error("queue details"))?;
    let mut current = None;
    for item in list {
        if item.is_null() {
            return Err(shape_error("queue item"));
        }
        if item.get("downloadId") == source.get("downloadId")
            && item.get("outputPath") == source.get("folder")
        {
            current = Some(item);
            break;
        }
    }
    let gone = || {
        Fail::Status(
            409,
            String::from("This download no longer requires manual import. Refresh and try again."),
        )
    };
    let current = current.ok_or_else(gone)?;
    match interactive(current) {
        Some(true) => Ok(()),
        Some(false) => Err(gone()),
        None => Err(shape_error("queue item")),
    }
}

/// `getManualImportCandidates({ folder, downloadId })`.
async fn candidates(arr: &ArrServer<'_>, source: &Value) -> Result<Value, ArrError> {
    let mut q = vec![("filterExistingFiles", String::from("true"))];
    for (param, key) in [("folder", "folder"), ("downloadId", "downloadId")] {
        if let Some(v) = source.get(key).filter(|v| truthy(Some(v))) {
            q.push((param, js_string(Some(v)).into_owned()));
        }
    }
    arr.get("/manualimport", &q).await
}

/// `x?.length` as a truthy check.
const fn has_length(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::String(s)) => !s.is_empty(),
        _ => false,
    }
}

/// What the Arr left out of a candidate that an import needs. A rematched
/// Sonarr 4 candidate names its series by `seriesId` only.
fn missing(candidate: &Value, radarr: bool) -> Vec<&'static str> {
    let has = |k: &str| truthy(candidate.get(k));
    let mut out = Vec::new();
    if radarr {
        if !has("movie") {
            out.push("movie");
        }
    } else {
        if !has("series") && !has("seriesId") {
            out.push("series");
        }
        if candidate.get("seasonNumber").is_none_or(Value::is_null) {
            out.push("seasonNumber");
        }
        if !has_length(candidate.get("episodes")) {
            out.push("episodes");
        }
    }
    if !has("quality") {
        out.push("quality");
    }
    if !has_length(candidate.get("languages")) {
        out.push("languages");
    }
    out
}

/// `isCompleteImportCandidate`.
fn complete(candidate: &Value, radarr: bool) -> bool {
    missing(candidate, radarr).is_empty()
}

/// Whether a file is ready once Foreseerr fills in what the user chose:
/// the series and episodes of picked episodes, a quality or languages.
fn complete_for_import(file: &Value, radarr: bool, mapped: bool) -> bool {
    missing(file, radarr)
        .iter()
        .all(|field| mapped && matches!(*field, "series" | "seasonNumber" | "episodes"))
}

/// `candidateResponse`: the candidate's public fields with a token for it.
fn candidate_response(candidate: &Value, c: &Context, user_id: i64, source: &Value) -> Value {
    let mut stored = Map::new();
    stored.insert(String::from("candidate"), candidate.clone());
    stored.insert(String::from("source"), source.clone());
    let token = servarrtokens::issue(
        c.token(user_id, "import-candidate", Value::Object(stored)),
        900,
    );
    let names = |key: &str, keep_empty: bool| -> Value {
        match candidate.get(key) {
            Some(Value::Array(items)) => Value::Array(
                items
                    .iter()
                    .map(|i| i.get("name").cloned().unwrap_or(Value::Null))
                    .filter(|n| keep_empty || truthy(Some(n)))
                    .collect(),
            ),
            _ => Value::Array(Vec::new()),
        }
    };
    let mut out = Map::new();
    out.insert(String::from("token"), Value::from(token));
    put(&mut out, "source", source.get("label").cloned());
    for key in ["name", "relativePath", "folderName", "size"] {
        put(&mut out, key, candidate.get(key).cloned());
    }
    put(
        &mut out,
        "quality",
        chain(candidate, &["quality", "quality", "name"]),
    );
    put(
        &mut out,
        "qualityId",
        chain(candidate, &["quality", "quality", "id"]),
    );
    out.insert(String::from("languages"), names("languages", false));
    out.insert(
        String::from("languageIds"),
        match candidate.get("languages") {
            Some(Value::Array(items)) => {
                Value::Array(items.iter().filter_map(|i| i.get("id").cloned()).collect())
            }
            _ => Value::Array(Vec::new()),
        },
    );
    put(
        &mut out,
        "releaseGroup",
        candidate.get("releaseGroup").cloned(),
    );
    out.insert(String::from("customFormats"), names("customFormats", true));
    put(
        &mut out,
        "customFormatScore",
        candidate.get("customFormatScore").cloned(),
    );
    out.insert(
        String::from("rejections"),
        or_empty_list(candidate.get("rejections")),
    );
    put(
        &mut out,
        "seasonNumber",
        candidate.get("seasonNumber").cloned(),
    );
    out.insert(
        String::from("episodes"),
        or_empty_list(candidate.get("episodes")),
    );
    out.insert(
        String::from("complete"),
        Value::Bool(complete(candidate, c.radarr)),
    );
    out.insert(
        String::from("missing"),
        Value::Array(
            missing(candidate, c.radarr)
                .into_iter()
                .map(Value::from)
                .collect(),
        ),
    );
    put(&mut out, "unsafe", unsafe_kind(candidate).map(Value::from));
    if !c.radarr && multi_season(candidate, source) {
        out.insert(String::from("multiSeason"), Value::Bool(true));
    }
    Value::Object(out)
}

/// Auth, the `is4k` query and the media id `depth` segments from the end.
fn read_route(ctx: &Ready<'_>, depth: usize) -> Result<(i64, i64, bool), super::Fallback> {
    let user = ctx.authenticated(MANAGE_REQUESTS)?.id;
    let q = query(ctx, &["is4k"])?;
    Ok((user, ctx.path_id(depth)?, query_is4k(&q)?))
}

/// Auth for a write without a query.
fn write_route(ctx: &Ready<'_>) -> Result<i64, super::Fallback> {
    ctx.no_query()?;
    Ok(ctx.authenticated(MANAGE_REQUESTS)?.id)
}

/// The intervention id of a sources query, if it names one.
fn query_intervention(q: &[(String, String)]) -> Result<Option<i64>, String> {
    query_value(q, "interventionId")
        .map(|v| {
            v.parse::<i64>()
                .map_err(|_| String::from("interventionId isn't an integer"))
        })
        .transpose()
}

/// `GET /media/{id}/servarr/imports/sources`. With `interventionId`, only
/// that intervention's own download is offered.
pub(super) fn sources<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let parsed = ctx.authenticated(MANAGE_REQUESTS).and_then(|user| {
            let q = query(ctx, &["is4k", "interventionId"])?;
            Ok((
                user.id,
                ctx.path_id(3)?,
                query_is4k(&q)?,
                query_intervention(&q)?,
            ))
        });
        let (user, id, is4k, intervention) = match parsed {
            Ok(v) => v,
            Err(why) => return Outcome::forward(why),
        };
        let result = async {
            let c = resolve(ctx, id, is4k).await?;
            let mut found = current_sources(&c, &c.arr(ctx)).await?;
            if let Some(iid) = intervention {
                let download = intervention_download(ctx, &c, iid).await?;
                found.retain(|s| {
                    matches!(s.get("downloadId"), Some(Value::String(d)) if Some(d.as_str()) == download.as_deref())
                });
            }
            let list: Vec<Value> = found
                .into_iter()
                .map(|source| {
                    let mut out = Map::new();
                    put(&mut out, "kind", source.get("kind").cloned());
                    put(&mut out, "label", source.get("label").cloned());
                    let token = servarrtokens::issue(c.token(user, "import-source", source), 900);
                    let mut entry = Map::new();
                    entry.insert(String::from("token"), Value::from(token));
                    entry.extend(out);
                    Value::Object(entry)
                })
                .collect();
            let mut out = Map::new();
            put(&mut out, "nativeUrl", c.native_url.clone().map(Value::from));
            out.insert(String::from("sources"), Value::Array(list));
            Step::Ok(Value::Object(out))
        }
        .await;
        match result {
            Ok(body) => ctx.json(&body),
            Err(fail) => answer(ctx, fail, true),
        }
    })
}

/// JavaScript's `string.length`.
fn js_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// `POST /media/{id}/servarr/imports/scan`.
pub(super) fn scan<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let parsed = write_route(ctx).and_then(|user| {
            let b = body(ctx)?;
            Ok((
                user,
                ctx.path_id(3)?,
                body_text(b, "sourceToken")?.to_owned(),
                body_flag(b, "is4k")?,
            ))
        });
        let (user, id, token, is4k) = match parsed {
            Ok(v) => v,
            Err(why) => return Outcome::forward(why),
        };
        if js_len(&token) > 128 {
            return ctx.error(400, "Choose an import source.");
        }
        let result = async {
            let c = resolve(ctx, id, is4k).await?;
            let source = redeem(&token, &c, user, "import-source")?.value;
            let arr = c.arr(ctx);
            assert_current(&c, &arr, &source).await?;
            let found = candidates(&arr, &source).await?;
            let list = found
                .as_array()
                .filter(|l| l.iter().all(|v| !v.is_null()))
                .ok_or_else(|| shape_error("candidates"))?;
            let mut out = Map::new();
            put(&mut out, "source", source.get("label").cloned());
            out.insert(
                String::from("candidates"),
                Value::Array(
                    list.iter()
                        .map(|cand| candidate_response(cand, &c, user, &source))
                        .collect(),
                ),
            );
            Step::Ok(Value::Object(out))
        }
        .await;
        match result {
            Ok(body) => ctx.json(&body),
            Err(fail) => {
                tracing::error!("Servarr manual import scan failed: {fail:?}");
                answer(ctx, fail, false)
            }
        }
    })
}

/// The integers of a body list, or why the validator would judge it.
fn int_list(v: Option<&Value>, key: &str) -> Result<Vec<i64>, String> {
    v.and_then(Value::as_array)
        .and_then(|items| items.iter().map(Value::as_i64).collect::<Option<Vec<_>>>())
        .ok_or_else(|| format!("{key} isn't a list of integers"))
}

/// `[...new Set(ids)]`.
fn dedupe<T: PartialEq + Clone>(ids: &[T]) -> Vec<T> {
    let mut out: Vec<T> = Vec::new();
    for id in ids {
        if !out.contains(id) {
            out.push(id.clone());
        }
    }
    out
}

/// The rematched candidate Sonarr answered, with the file details it left
/// out taken from the candidate before the rematch: Sonarr 4 answers only
/// the match (`seriesId`, episodes, quality…), without the file's name,
/// path or size, and Sonarr 5 without its folder.
fn rematched(answer: &Value, before: Option<&Value>) -> Value {
    let (Value::Object(answer), Some(Value::Object(before))) = (answer, before) else {
        return answer.clone();
    };
    let mut out = answer.clone();
    for key in ["name", "relativePath", "folderName", "size"] {
        if out.get(key).is_none_or(Value::is_null) {
            if let Some(value) = before.get(key) {
                out.insert(key.to_owned(), value.clone());
            }
        }
    }
    Value::Object(out)
}

/// The ids of a series' episodes.
async fn episode_ids(c: &Context, arr: &ArrServer<'_>) -> Step<Vec<Value>> {
    Ok(arr
        .episodes(c.external_id)
        .await?
        .iter()
        .filter_map(|e| e.get("id").cloned())
        .collect())
}

/// `POST /media/{id}/servarr/imports/reprocess`.
pub(super) fn reprocess<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let parsed = write_route(ctx).and_then(|user| {
            let b = body(ctx)?;
            Ok((
                user,
                ctx.path_id(3)?,
                body_text(b, "candidateToken")?.to_owned(),
                int_list(b.get("episodeIds"), "episodeIds")?,
                body_flag(b, "is4k")?,
            ))
        });
        let (user, id, token, ids, is4k) = match parsed {
            Ok(v) => v,
            Err(why) => return Outcome::forward(why),
        };
        if js_len(&token) > 128 || ids.is_empty() || ids.len() > 100 {
            return ctx.error(400, "Choose valid episodes to rematch.");
        }
        let result = async {
            let c = resolve(ctx, id, is4k).await?;
            if c.radarr {
                return Err(Fail::Status(
                    400,
                    String::from("Episode rematching is only available for Sonarr."),
                ));
            }
            let stored = redeem(&token, &c, user, "import-candidate")?.value;
            // Sonarr's rematch drops the "Caution" rejections, so an unsafe
            // file is refused here rather than coming back clean.
            refuse_unsafe(stored.get("candidate").unwrap_or(&Value::Null))?;
            let source = stored.get("source").cloned().unwrap_or(Value::Null);
            let arr = c.arr(ctx);
            assert_current(&c, &arr, &source).await?;
            let valid = episode_ids(&c, &arr).await?;
            let ids = dedupe(&ids);
            if ids.iter().any(|id| !valid.contains(&Value::from(*id))) {
                return Err(Fail::Status(
                    400,
                    String::from("Every selected episode must belong to this series."),
                ));
            }
            let before = stored.get("candidate");
            let mut file = before
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            file.insert(String::from("seriesId"), Value::from(c.external_id));
            file.insert(
                String::from("episodeIds"),
                Value::Array(ids.iter().map(|i| Value::from(*i)).collect()),
            );
            let answered = arr
                .request(
                    Method::POST,
                    "/manualimport",
                    &[],
                    Some(&Value::Array(vec![Value::Object(file)])),
                    arr.timeout_ms,
                )
                .await?;
            let Some(first) = answered
                .as_array()
                .and_then(|l| l.first())
                .filter(|v| truthy(Some(v)))
            else {
                return Err(Fail::Status(
                    502,
                    String::from("Sonarr did not return a rematched import candidate."),
                ));
            };
            servarrtokens::remove(&token);
            Ok(candidate_response(
                &rematched(first, before),
                &c,
                user,
                &source,
            ))
        }
        .await;
        match result {
            Ok(body) => ctx.json(&body),
            Err(fail) => answer(ctx, fail, false),
        }
    })
}

/// `GET /media/{id}/servarr/imports`.
pub(super) fn list<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let (user, id, is4k) = match read_route(ctx, 2) {
            Ok(v) => v,
            Err(why) => return Outcome::forward(why),
        };
        let result = async {
            let c = resolve(ctx, id, is4k).await?;
            let arr = c.arr(ctx);
            let found = current_sources(&c, &arr).await?;
            let lists = futures_join(&arr, &found).await;
            let mut pairs: Vec<(Value, &Value)> = Vec::new();
            for (list, source) in lists.into_iter().zip(found.iter()) {
                let list = list?;
                let Some(items) = list.as_array().filter(|l| l.iter().all(|v| !v.is_null())) else {
                    return Err(Fail::Forward(String::from(
                        "candidates the handler would trip over",
                    )));
                };
                pairs.extend(items.iter().map(|cand| (cand.clone(), source)));
            }
            let mut seen: Vec<Option<Value>> = Vec::new();
            let mut out_list = Vec::new();
            for (cand, source) in &pairs {
                let path = cand.get("path").cloned();
                let comparable = !matches!(path, Some(Value::Object(_) | Value::Array(_)));
                if comparable && seen.contains(&path) {
                    continue;
                }
                seen.push(path);
                out_list.push(candidate_response(cand, &c, user, source));
            }
            let mut out = Map::new();
            out.insert(String::from("candidates"), Value::Array(out_list));
            Step::Ok(Value::Object(out))
        }
        .await;
        match result {
            Ok(body) => ctx.json(&body),
            Err(fail) => answer(ctx, fail, true),
        }
    })
}

/// Every source's candidates, fetched concurrently like `Promise.all`.
async fn futures_join(arr: &ArrServer<'_>, sources: &[Value]) -> Vec<Result<Value, ArrError>> {
    let jobs: Vec<crate::jellyfin::Job<'_, Result<Value, ArrError>>> = sources
        .iter()
        .map(|source| {
            let job: crate::jellyfin::Job<'_, _> = Box::pin(candidates(arr, source));
            job
        })
        .collect();
    crate::jellyfin::join_all(jobs).await
}

/// The body of `POST /imports` as the validator lets it through.
#[derive(Debug, Clone)]
struct ImportBody {
    tokens: Vec<String>,
    copy: bool,
    is4k: bool,
    acknowledge: bool,
    mappings: Vec<(String, Vec<i64>)>,
    overrides: Vec<Override>,
    intervention: Option<i64>,
}

/// A quality or languages the user chose for a file the Arr misread.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Override {
    token: String,
    quality: Option<i64>,
    languages: Option<Vec<i64>>,
}

fn overrides(v: Option<&Value>) -> Result<Vec<Override>, String> {
    let bad = || String::from("overrides the validator judges");
    match v {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                let token = item
                    .get("candidateToken")
                    .and_then(Value::as_str)
                    .ok_or_else(bad)?
                    .to_owned();
                let quality = match item.get("qualityId") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_i64().ok_or_else(bad)?),
                };
                let languages = match item.get("languageIds") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(int_list(Some(v), "languageIds")?),
                };
                Ok(Override {
                    token,
                    quality,
                    languages,
                })
            })
            .collect(),
        Some(_) => Err(bad()),
    }
}

fn import_body(b: &Map<String, Value>) -> Result<ImportBody, String> {
    let tokens = b
        .get("candidateTokens")
        .and_then(Value::as_array)
        .and_then(|l| {
            l.iter()
                .map(|t| t.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| String::from("candidateTokens isn't a list of strings"))?;
    let copy = match b.get("importMode").and_then(Value::as_str) {
        Some("copy") => true,
        Some("move") => false,
        _ => return Err(String::from("importMode outside the enum")),
    };
    let mappings = match b.get("episodeMappings") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                Some((
                    item.get("candidateToken")?.as_str()?.to_owned(),
                    int_list(item.get("episodeIds"), "episodeIds").ok()?,
                ))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| String::from("episodeMappings the validator judges"))?,
        Some(_) => return Err(String::from("episodeMappings isn't a list")),
    };
    let intervention = match b.get("interventionId") {
        None => None,
        Some(v) => Some(
            v.as_i64()
                .ok_or_else(|| String::from("interventionId isn't an integer"))?,
        ),
    };
    Ok(ImportBody {
        tokens,
        copy,
        is4k: body_flag(b, "is4k")?,
        acknowledge: body_flag(b, "acknowledgeRejections")?,
        mappings,
        overrides: overrides(b.get("overrides"))?,
        intervention,
    })
}

/// `POST /media/{id}/servarr/imports`.
pub(super) fn import<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let parsed =
            write_route(ctx).and_then(|user| Ok((user, ctx.path_id(2)?, import_body(body(ctx)?)?)));
        let (user, id, b) = match parsed {
            Ok(v) => v,
            Err(why) => return Outcome::forward(why),
        };
        match run_import(ctx, user, id, &b).await {
            Ok(body) => ctx.json_with(202, &body),
            Err(fail) => answer(ctx, fail, false),
        }
    })
}

/// The intervention a manual import may resolve, checked against the
/// import.
async fn import_intervention(
    ctx: &Ready<'_>,
    c: &Context,
    id: i64,
    sources: &[Value],
) -> Step<i64> {
    let download = intervention_download(ctx, c, id).await?;
    if sources.iter().all(|s| {
        matches!(s.get("downloadId"), Some(Value::String(d)) if Some(d.as_str()) == download.as_deref())
    }) {
        Ok(id)
    } else {
        Err(invalid_intervention())
    }
}

fn invalid_intervention() -> Fail {
    Fail::Status(
        409,
        String::from("This intervention is not valid for the selected import."),
    )
}

/// The download of an active, importable intervention of this title.
async fn intervention_download(ctx: &Ready<'_>, c: &Context, id: i64) -> Step<Option<String>> {
    let record = interventions::load(&ctx.state.db, id)
        .await
        .map_err(|e| Fail::Status(500, format!("{e:#}")))?;
    let external = c.external_id;
    record
        .filter(|r| {
            r.state == "active"
                && r.manual_import_capable
                && r.media_id == c.media_id
                && r.service_id == c.service_id
                && external == r.external_service_id
                && r.is4k == c.is4k
        })
        .map(|r| r.download_id)
        .ok_or_else(invalid_intervention)
}

async fn run_import(ctx: &Ready<'_>, user: i64, id: i64, b: &ImportBody) -> Step<Value> {
    let c = resolve(ctx, id, b.is4k).await?;
    if b.tokens.is_empty()
        || b.tokens.len() > 100
        || b.tokens.iter().any(|t| t.is_empty() || js_len(t) > 128)
    {
        return Err(Fail::Status(
            400,
            String::from("Select between one and 100 files to import."),
        ));
    }
    let stored: Vec<Value> = b
        .tokens
        .iter()
        .map(|t| redeem(t, &c, user, "import-candidate").map(|r| r.value))
        .collect::<Step<Vec<_>>>()?;
    let sources: Vec<Value> = stored
        .iter()
        .map(|s| s.get("source").cloned().unwrap_or(Value::Null))
        .collect();
    safe_to_import(&c, b, &stored)?;
    let arr = c.arr(ctx);
    for source in &sources {
        assert_current(&c, &arr, source).await?;
    }
    let mut files: Vec<Map<String, Value>> = stored
        .iter()
        .map(|s| {
            s.get("candidate")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default()
        })
        .collect();
    let intervention = match b.intervention {
        Some(iid) => Some(import_intervention(ctx, &c, iid, &sources).await?),
        None => None,
    };
    apply_overrides(&c, &arr, &mut files, b).await?;
    let mapped = |index: usize| {
        b.tokens.get(index).is_some_and(|token| {
            b.mappings
                .iter()
                .any(|(t, ids)| t == token && !ids.is_empty())
        })
    };
    if files
        .iter()
        .enumerate()
        .any(|(index, f)| !complete_for_import(&Value::Object(f.clone()), c.radarr, mapped(index)))
    {
        return Err(Fail::Status(
            409,
            String::from("One or more files need additional Arr metadata before importing."),
        ));
    }
    if files.iter().any(|f| has_length(f.get("rejections"))) && !b.acknowledge {
        return Err(Fail::Status(
            409,
            String::from("Confirm import rejection warnings before importing."),
        ));
    }
    assign_targets(&c, &arr, &mut files, b).await?;
    run_command(ctx, &c, &arr, files, b, user, intervention).await
}

/// Refuses, before anything is asked of the Arr, a file that isn't a
/// video file or is flagged as potentially dangerous or executable (no
/// acknowledgement lets it through), and a file of a multi-season download
/// the user didn't pick episodes for.
fn safe_to_import(c: &Context, b: &ImportBody, stored: &[Value]) -> Step<()> {
    let candidate = |s: &Value| s.get("candidate").cloned().unwrap_or(Value::Null);
    for s in stored {
        refuse_unsafe(&candidate(s))?;
    }
    if c.radarr {
        return Ok(());
    }
    let unpicked = stored.iter().zip(&b.tokens).any(|(s, token)| {
        multi_season(&candidate(s), s.get("source").unwrap_or(&Value::Null))
            && !b
                .mappings
                .iter()
                .any(|(t, ids)| t == token && !ids.is_empty())
    });
    if unpicked {
        return Err(Fail::Status(
            409,
            String::from(
                "Choose the episodes of every file from a multi-season download before importing.",
            ),
        ));
    }
    Ok(())
}

/// The qualities (whole, as an import sends them) and languages
/// (`{ id, name }`) the Arr offers. `Unknown` (id 0) is left out: it is
/// what made a file incomplete in the first place.
async fn import_options(arr: &ArrServer<'_>) -> Step<(Vec<Value>, Vec<Value>)> {
    let named = |v: &Value| {
        v.get("id").and_then(Value::as_i64).is_some_and(|id| id > 0)
            && v.get("name").is_some_and(Value::is_string)
    };
    let definitions = arr.get("/qualitydefinition", &[]).await?;
    let qualities = definitions
        .as_array()
        .ok_or_else(|| shape_error("quality definitions"))?
        .iter()
        .filter_map(|d| d.get("quality"))
        .filter(|q| named(q))
        .cloned()
        .collect();
    let languages = arr.get("/language", &[]).await?;
    let languages = languages
        .as_array()
        .ok_or_else(|| shape_error("languages"))?
        .iter()
        .filter(|l| named(l))
        .map(|l| serde_json::json!({ "id": l.get("id"), "name": l.get("name") }))
        .collect();
    Ok((qualities, languages))
}

/// `GET /media/{id}/servarr/imports/options`: the qualities and languages
/// a file can be imported as.
pub(super) fn options<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let (_, id, is4k) = match read_route(ctx, 3) {
            Ok(v) => v,
            Err(why) => return Outcome::forward(why),
        };
        let result = async {
            let c = resolve(ctx, id, is4k).await?;
            let (qualities, languages) = import_options(&c.arr(ctx)).await?;
            let name = |v: &Value| {
                serde_json::json!({ "id": v.get("id").cloned(), "name": v.get("name").cloned() })
            };
            Step::Ok(serde_json::json!({
                "qualities": qualities.iter().map(name).collect::<Vec<_>>(),
                "languages": languages,
            }))
        }
        .await;
        match result {
            Ok(body) => ctx.json(&body),
            Err(fail) => answer(ctx, fail, true),
        }
    })
}

/// The quality and languages the user chose, on the files they chose them
/// for. A quality keeps the file's revision (proper, repack).
async fn apply_overrides(
    c: &Context,
    arr: &ArrServer<'_>,
    files: &mut [Map<String, Value>],
    b: &ImportBody,
) -> Step<()> {
    // A cleared choice sets neither, and changes nothing.
    if !b
        .overrides
        .iter()
        .any(|o| o.quality.is_some() || o.languages.is_some())
    {
        return Ok(());
    }
    let (qualities, languages) = import_options(arr).await?;
    let unknown = || {
        Fail::Status(
            400,
            format!(
                "Choose a quality and languages {} offers.",
                if c.radarr { "Radarr" } else { "Sonarr" }
            ),
        )
    };
    for (index, file) in files.iter_mut().enumerate() {
        let Some(token) = b.tokens.get(index) else {
            continue;
        };
        let Some(choice) = b.overrides.iter().rev().find(|o| &o.token == token) else {
            continue;
        };
        if let Some(qid) = choice.quality {
            let quality = qualities
                .iter()
                .find(|q| q.get("id").and_then(Value::as_i64) == Some(qid))
                .ok_or_else(unknown)?;
            let revision = chain(&Value::Object(file.clone()), &["quality", "revision"])
                .filter(Value::is_object)
                .unwrap_or_else(|| serde_json::json!({"version": 1, "real": 0, "isRepack": false}));
            file.insert(
                String::from("quality"),
                serde_json::json!({ "quality": quality, "revision": revision }),
            );
        }
        if let Some(ids) = &choice.languages {
            if ids.is_empty() {
                return Err(unknown());
            }
            let chosen = dedupe(ids)
                .iter()
                .map(|lid| {
                    languages
                        .iter()
                        .find(|l| l.get("id").and_then(Value::as_i64) == Some(*lid))
                        .cloned()
                        .ok_or_else(unknown)
                })
                .collect::<Step<Vec<_>>>()?;
            file.insert(String::from("languages"), Value::Array(chosen));
        }
    }
    Ok(())
}

/// `movieId`, or `seriesId` and the chosen (or matched) episodes, on every
/// file.
async fn assign_targets(
    c: &Context,
    arr: &ArrServer<'_>,
    files: &mut [Map<String, Value>],
    b: &ImportBody,
) -> Step<()> {
    if c.radarr {
        for file in files.iter_mut() {
            file.insert(String::from("movieId"), Value::from(c.external_id));
        }
        return Ok(());
    }
    let valid = episode_ids(c, arr).await?;
    for (index, file) in files.iter_mut().enumerate() {
        let token = b.tokens.get(index).map_or("", String::as_str);
        let mapped = b
            .mappings
            .iter()
            .rev()
            .find(|(t, _)| t == token)
            .map(|(_, ids)| ids.iter().map(|i| Value::from(*i)).collect::<Vec<_>>());
        let ids: Vec<Value> = mapped.unwrap_or_else(|| match file.get("episodes") {
            Some(Value::Array(eps)) => eps
                .iter()
                .map(|e| e.get("id").cloned().unwrap_or(Value::Null))
                .collect(),
            _ => Vec::new(),
        });
        if ids.is_empty() || ids.iter().any(|id| !valid.contains(id)) {
            return Err(Fail::Status(
                400,
                String::from("Choose valid episodes for every selected file."),
            ));
        }
        file.insert(String::from("seriesId"), Value::from(c.external_id));
        file.insert(String::from("episodeIds"), Value::Array(dedupe(&ids)));
    }
    Ok(())
}

/// The `ManualImport` command, the intervention claimed around it, and
/// the command token.
async fn run_command(
    ctx: &Ready<'_>,
    c: &Context,
    arr: &ArrServer<'_>,
    files: Vec<Map<String, Value>>,
    b: &ImportBody,
    user: i64,
    intervention: Option<i64>,
) -> Step<Value> {
    let db = &ctx.state.db;
    if let Some(iid) = intervention {
        let claimed = interventions::start_import(db, iid, user)
            .await
            .map_err(|e| Fail::Status(500, format!("{e:#}")))?;
        if !claimed {
            return Err(Fail::Status(
                409,
                String::from("This warning is already being handled."),
            ));
        }
    }
    let mut command_body = Map::new();
    command_body.insert(String::from("name"), Value::from("ManualImport"));
    command_body.insert(
        String::from("files"),
        Value::Array(files.into_iter().map(Value::Object).collect()),
    );
    command_body.insert(
        String::from("importMode"),
        Value::from(if b.copy { "copy" } else { "move" }),
    );
    let command = match arr.command(&Value::Object(command_body)).await {
        Ok(command) => command,
        Err(e) => {
            if let Some(iid) = intervention {
                if let Err(err) = interventions::fail_import(db, iid, Some(&e.message())).await {
                    tracing::error!("Failed to release intervention {iid}: {err:#}");
                }
            }
            return Err(Fail::Arr(e));
        }
    };
    for token in &b.tokens {
        servarrtokens::remove(token);
    }
    let mut value = Map::new();
    put(&mut value, "commandId", command.get("id").cloned());
    put(&mut value, "interventionId", intervention.map(Value::from));
    let token = servarrtokens::issue(c.token(user, "command", Value::Object(value)), 3600);
    let mut out = Map::new();
    out.insert(String::from("accepted"), Value::Bool(true));
    out.insert(String::from("commandToken"), Value::from(token));
    put(&mut out, "status", command.get("status").cloned());
    Ok(Value::Object(out))
}

/// `GET /media/{id}/servarr/commands/{token}`.
pub(super) fn command<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let (user, id, is4k) = match read_route(ctx, 3) {
            Ok(v) => v,
            Err(why) => return Outcome::forward(why),
        };
        let token = ctx.req.uri.path().rsplit('/').next().unwrap_or("");
        if token.contains('%') {
            return Outcome::forward(String::from("an encoded token; Express decodes it"));
        }
        let result = async {
            let c = resolve(ctx, id, is4k).await?;
            let value = redeem(token, &c, user, "command")?.value;
            let arr = c.arr(ctx);
            let found = arr
                .get(
                    &format!("/command/{}", js_string(value.get("commandId"))),
                    &[],
                )
                .await?;
            let status = match found.get("status") {
                None | Some(Value::Null) => String::from("unknown"),
                Some(Value::String(s)) => s.to_lowercase(),
                Some(_) => return Err(shape_error("command status")),
            };
            if let Some(iid) = value
                .get("interventionId")
                .filter(|v| truthy(Some(v)))
                .and_then(Value::as_i64)
            {
                let db = &ctx.state.db;
                let done = match status.as_str() {
                    "completed" => interventions::resolve_import(db, iid, user).await,
                    "failed" | "aborted" => {
                        let message = found.get("message").and_then(Value::as_str);
                        interventions::fail_import(db, iid, message).await
                    }
                    _ => Ok(()),
                };
                done.map_err(|e| Fail::Status(500, format!("{e:#}")))?;
            }
            let mut out = Map::new();
            out.insert(String::from("status"), Value::from(status));
            put(&mut out, "message", found.get("message").cloned());
            put(&mut out, "queuedAt", found.get("queued").cloned());
            put(&mut out, "startedAt", found.get("started").cloned());
            put(&mut out, "endedAt", found.get("ended").cloned());
            Step::Ok(Value::Object(out))
        }
        .await;
        match result {
            Ok(body) => ctx.json(&body),
            Err(fail) => answer(ctx, fail, false),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn queue_and_candidates() {
        let item = json!({"status": "completed", "trackedDownloadStatus": "Warning", "downloadId": "d", "outputPath": "/x", "title": "T"});
        assert_eq!(interactive(&item), Some(true), "interactive");
        assert_eq!(interactive(&Value::Null), None, "null throws");
        assert_eq!(
            interactive(&json!({"status": 3})),
            None,
            "a number has no toLowerCase"
        );
        assert_eq!(interactive(&json!(5)), Some(false), "a number item");
        assert_eq!(
            source_for(&item),
            json!({"kind": "queue", "label": "T", "folder": "/x", "downloadId": "d"}),
            "source"
        );
        let cand = json!({"series": {}, "seasonNumber": 1, "episodes": [{"id": 1}], "quality": {}, "languages": [{"name": "English"}, {}]});
        assert!(complete(&cand, false), "complete for sonarr");
        assert!(!complete(&cand, true), "no movie for radarr");
        assert_eq!(dedupe(&[3, 1, 3]), vec![3, 1], "first occurrence kept");
        assert_eq!(js_len("a😀"), 3, "utf-16 length");
        assert!(
            complete(
                &json!({"seriesId": 3, "seasonNumber": 1, "episodes": [{"id": 1}], "quality": {}, "languages": [{"name": "English"}]}),
                false
            ),
            "a rematched Sonarr 4 candidate names its series by id"
        );
        assert!(
            !complete(
                &json!({"seasonNumber": 1, "episodes": [{"id": 1}], "quality": {}, "languages": [{}]}),
                false
            ),
            "no series at all"
        );
        let raw = json!({"candidateTokens": ["a"], "importMode": "copy"});
        let parsed = raw.as_object().map(import_body);
        assert!(
            matches!(parsed, Some(Ok(ImportBody { copy: true, .. }))),
            "copy mode"
        );
    }

    #[test]
    fn missing_fields_and_choices() {
        let unmatched = json!({"quality": {}, "languages": [{"name": "English"}]});
        assert_eq!(
            missing(&unmatched, false),
            vec!["series", "seasonNumber", "episodes"],
            "Sonarr couldn't match the file"
        );
        assert!(
            complete_for_import(&unmatched, false, true),
            "picked episodes stand in for the match"
        );
        assert!(!complete_for_import(&unmatched, false, false));
        let unknown = json!({"movie": {}});
        assert_eq!(missing(&unknown, true), vec!["quality", "languages"]);
        assert!(
            !complete_for_import(&unknown, true, true),
            "picks never stand in for a quality"
        );
        let raw = json!({"candidateTokens": ["a"], "importMode": "move", "overrides": [
            {"candidateToken": "a", "qualityId": 7, "languageIds": [1, 1]},
            {"candidateToken": "b"}
        ]});
        let parsed = raw.as_object().map(import_body);
        assert_eq!(
            parsed.and_then(Result::ok).map(|b| b.overrides),
            Some(vec![
                Override {
                    token: String::from("a"),
                    quality: Some(7),
                    languages: Some(vec![1, 1]),
                },
                Override {
                    token: String::from("b"),
                    quality: None,
                    languages: None,
                },
            ])
        );
        let bad = json!({"candidateTokens": ["a"], "importMode": "move", "overrides": [{"candidateToken": "a", "qualityId": "x"}]});
        assert!(matches!(bad.as_object().map(import_body), Some(Err(_))));
    }

    #[test]
    fn sources_query_intervention() {
        let q = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        assert_eq!(query_intervention(&q(&[("is4k", "false")])), Ok(None));
        assert_eq!(
            query_intervention(&q(&[("interventionId", "12")])),
            Ok(Some(12))
        );
        assert!(query_intervention(&q(&[("interventionId", "x")])).is_err());
    }

    #[test]
    fn unsafe_files() {
        let typed =
            |code: &str| json!({"path": "/d/a.mkv", "rejections": [{"reason": "m", "code": code}]});
        assert_eq!(unsafe_kind(&typed("dangerousFile")), Some("dangerousFile"));
        assert_eq!(
            unsafe_kind(&typed("executableFile")),
            Some("executableFile")
        );
        assert_eq!(unsafe_kind(&typed("sample")), None, "another warning");
        assert_eq!(
            unsafe_kind(&json!({"rejections": [
                {"reason": "Caution: Found executable file with extension: '.exe'", "type": "permanent"}
            ]})),
            Some("executableFile"),
            "Sonarr 4 says it in words"
        );
        assert_eq!(
            unsafe_kind(&json!({"rejections": [
                {"reason": "Caution: Found potentially dangerous file with extension: .lnk"}
            ]})),
            Some("dangerousFile")
        );
        assert_eq!(
            unsafe_kind(&json!({"path": "/d/Show.S01E01.mkv.EXE", "rejections": []})),
            Some("executableFile"),
            "the file itself, any case"
        );
        assert_eq!(
            unsafe_kind(&json!({"path": "C:\\d\\x.scr"})),
            Some("dangerousFile"),
            "a Windows path"
        );
        assert_eq!(
            unsafe_kind(&json!({"relativePath": "Show/x.vbs"})),
            Some("dangerousFile")
        );
        assert_eq!(
            unsafe_kind(&json!({"path": "/d.exe/Show.S01E01.mkv"})),
            None,
            "only the file name counts"
        );
        assert_eq!(extension("/a/b.tar.GZ"), Some(String::from("gz")));
        assert_eq!(extension("/a/noext"), None);

        // Only video files: a single-file download is offered whatever it is.
        for name in [
            "setup.msi",
            "x.com",
            "x.jar",
            "x.js",
            "x.tar.gz",
            "x.nfo",
            "noext",
        ] {
            assert_eq!(
                unsafe_kind(&json!({"path": format!("/d/{name}"), "rejections": []})),
                Some("unsupportedExtension"),
                "{name}"
            );
        }
        for name in [
            "S01E01.MKV",
            "x.mp4",
            "x.dvr-ms",
            "x.m2ts",
            "x.iso",
            "x.mk3d",
        ] {
            assert_eq!(
                unsafe_kind(&json!({"path": format!("/d/{name}"), "relativePath": name})),
                None,
                "{name}"
            );
        }
        assert_eq!(
            unsafe_kind(&json!({"path": "/d/x.mkv", "relativePath": "x.msi"})),
            Some("unsupportedExtension"),
            "both names count"
        );
        assert_eq!(
            unsafe_kind(&json!({"rejections": []})),
            Some("unsupportedExtension"),
            "no name to check"
        );
        assert_eq!(
            unsafe_kind(&typed("userRejectedExtension")),
            Some("userRejectedExtension"),
            "Sonarr 5's typed user-rejected extension"
        );
        assert_eq!(
            unsafe_kind(&json!({"path": "/d/a.mkv", "rejections": [
                {"reason": "Caution: Found file with user defined rejected extension: '.mkv'"}
            ]})),
            Some("userRejectedExtension"),
            "Sonarr 4 says it in words"
        );
        assert_eq!(
            unsafe_kind(
                &json!({"path": "/d/a.mkv", "rejections": [{"reason": "Caution: something new"}]})
            ),
            Some("dangerousFile"),
            "any other caution"
        );
    }

    #[test]
    fn rematch_never_clears_unsafe() {
        // Sonarr's rematch answer has no "Caution" rejection; the stored
        // candidate is checked before the rematch is asked for.
        let flagged = json!({"path": "/d/a.mkv", "rejections": [
            {"reason": "Caution: Found potentially dangerous file with extension: .lnk", "code": "dangerousFile"}
        ]});
        assert!(
            matches!(refuse_unsafe(&flagged), Err(Fail::Status(409, _))),
            "a flagged file"
        );
        assert!(
            matches!(
                refuse_unsafe(&json!({"path": "/d/setup.msi"})),
                Err(Fail::Status(409, _))
            ),
            "not a video file"
        );
        assert_eq!(
            refuse_unsafe(&json!({"path": "/d/a.mkv", "rejections": [{"reason": "Sample"}]})),
            Ok(()),
            "a video file with other warnings"
        );
    }

    #[test]
    fn multi_season_downloads() {
        let pack = json!({
            "status": "completed", "trackedDownloadStatus": "warning", "downloadId": "d",
            "outputPath": "/x", "title": "Show.S01-S02",
            "seasons": [{"seasonNumber": 1}, {"seasonNumber": 2}]
        });
        let file = json!({"path": "/x/Show.S02E01.mkv", "rejections": []});
        assert!(
            !multi_season(&file, &source_for(&pack)),
            "Sonarr 5.0.0.2941 and later place a file that names its season"
        );
        let refused = json!({
            "status": "completed", "trackedDownloadStatus": "warning", "downloadId": "d",
            "outputPath": "/x", "title": "Show.S01-S02",
            "statusMessages": [
                {"title": "Show.S01-S02", "messages": ["Multi-season download, unable to import automatically"]}
            ]
        });
        let source = source_for(&refused);
        assert_eq!(source.get("multiSeason"), Some(&json!(true)), "source");
        assert!(
            multi_season(&file, &source),
            "from a download Sonarr refused"
        );
        assert!(
            multi_season(
                &json!({"rejections": [{"reason": "m", "code": "multiSeason"}]}),
                &Value::Null
            ),
            "Sonarr says so of the file"
        );
        assert!(!multi_season(&file, &source_for(&json!({"title": "T"}))));
        let body = |mappings: Vec<(String, Vec<i64>)>| ImportBody {
            tokens: vec![String::from("a")],
            copy: false,
            is4k: false,
            acknowledge: true,
            mappings,
            overrides: Vec::new(),
            intervention: None,
        };
        let c = Context {
            media_id: 1,
            tmdb_id: 1,
            is4k: false,
            radarr: false,
            external_id: 7,
            service_id: 1,
            service_name: None,
            native_url: None,
            server: Value::Null,
        };
        let stored = [json!({"candidate": file, "source": source})];
        assert!(
            matches!(
                safe_to_import(&c, &body(Vec::new()), &stored),
                Err(Fail::Status(409, _))
            ),
            "episodes not picked"
        );
        assert!(
            matches!(
                safe_to_import(&c, &body(vec![(String::from("a"), Vec::new())]), &stored),
                Err(Fail::Status(409, _))
            ),
            "an empty pick"
        );
        assert_eq!(
            safe_to_import(&c, &body(vec![(String::from("a"), vec![21])]), &stored),
            Ok(()),
            "picked"
        );
        let exe = [json!({"candidate": {"path": "/x/setup.exe"}, "source": {}})];
        assert!(
            matches!(
                safe_to_import(&c, &body(vec![(String::from("a"), vec![21])]), &exe),
                Err(Fail::Status(409, m)) if m.contains("dangerous or executable")
            ),
            "never, acknowledged or not"
        );
        let msi = [json!({"candidate": {"path": "/x/setup.msi"}, "source": {}})];
        assert!(
            matches!(
                safe_to_import(&c, &body(vec![(String::from("a"), vec![21])]), &msi),
                Err(Fail::Status(409, _))
            ),
            "nor a file that isn't a video"
        );
    }

    #[test]
    fn rematch_keeps_file_details() {
        let before = json!({
            "path": "/d/S01E02E03.mkv", "name": "S01E02E03", "relativePath": "S01E02E03.mkv",
            "folderName": "S01E02E03", "size": 20, "series": {"id": 3},
            "episodes": [{"id": 396}]
        });
        // Sonarr 4's answer to `POST /api/v3/manualimport`.
        let v4 = json!({
            "path": "/d/S01E02E03.mkv", "seriesId": 3, "seasonNumber": 1,
            "episodes": [{"id": 396}, {"id": 397}], "rejections": []
        });
        assert_eq!(
            rematched(&v4, Some(&before)),
            json!({
                "path": "/d/S01E02E03.mkv", "seriesId": 3, "seasonNumber": 1,
                "episodes": [{"id": 396}, {"id": 397}], "rejections": [],
                "name": "S01E02E03", "relativePath": "S01E02E03.mkv",
                "folderName": "S01E02E03", "size": 20
            }),
            "the file details carry over, the match is Sonarr's"
        );
        let v5 = json!({"name": "renamed", "size": 21, "series": {"id": 3}});
        assert_eq!(
            rematched(&v5, Some(&before)),
            json!({
                "name": "renamed", "size": 21, "series": {"id": 3},
                "relativePath": "S01E02E03.mkv", "folderName": "S01E02E03"
            }),
            "what Sonarr answered wins"
        );
        assert_eq!(
            rematched(&json!(5), Some(&before)),
            json!(5),
            "not an object"
        );
        assert_eq!(rematched(&v4, None), v4, "nothing to carry over");
    }
}
