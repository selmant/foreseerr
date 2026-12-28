//! Imported Sonarr episodes without a required audio or subtitle
//! language (see [`crate::sonarrtracks`]).
//!
//! Sonarr can refuse a release by its audio language before grabbing it
//! (a Language custom format), but it can't see subtitles before a file
//! is imported and never refuses an import over its tracks. So after each
//! import Foreseerr reads the file's tracks, and a file of a mapped series
//! that lacks a required language becomes a `tracks` intervention. An
//! admin replaces it (the file is deleted, the release blocklisted and the
//! episode searched again) or keeps it.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use axum::http::Method;
use serde_json::{json, Map, Value};

use super::interventions::{
    date_bind, date_param, js_slice, load, public_json, save, Intervention, TRACKS,
};
use super::mediawrite::MANAGE_REQUESTS;
use super::{Outcome, Ready, Table};
use crate::clock::Utc;
use crate::db::{Bind, Db};
use crate::jobs::syncutil::http_status;
use crate::serviceslot::{opted_in, Slot};
use crate::settings::public::truthy;
use crate::settings::Settings;
use crate::sonarrtracks::{file_tracks, messages, missing, rule_for, server_has_rule};
use crate::state::AppState;

type Native<'a> = Pin<Box<dyn Future<Output = Outcome> + Send + 'a>>;

/// This module's routes.
pub(super) const ROUTES: &Table = &[
    (
        "/api/v1/servarr/interventions/{id}/replace",
        Method::POST,
        replace,
    ),
    (
        "/api/v1/servarr/interventions/{id}/keep",
        Method::POST,
        keep,
    ),
];

/// How often a server's imports are checked.
const INTERVAL: Duration = Duration::from_mins(5);
/// How far back the first check after a start looks.
const FIRST_LOOKBACK_MS: i64 = 24 * 3_600_000;
/// How far each check reaches back into the previous one, for imports
/// Sonarr dates a little before it lists them.
const OVERLAP_MS: i64 = 10 * 60_000;
/// How long a file that is still there may yet go through the delete of a
/// replace that failed or was interrupted.
const DELETE_GRACE_MS: i64 = 3_600_000;
/// How long after an interrupted replace its file may still be missed.
/// Older versions left such records for good, and an episode deleted since
/// then was deleted on purpose.
const INTERRUPTED_MS: i64 = 86_400_000;
/// Sonarr's `EpisodeHistoryEventType.DownloadFolderImported`.
const IMPORTED: i64 = 3;

/// Server id → when it was last checked and where the next check starts.
static WATERMARKS: LazyLock<Mutex<HashMap<i64, (Instant, i64)>>> = LazyLock::new(Mutex::default);

/// The records (by id) whose file this process is replacing. A `rejecting`
/// one that isn't here was interrupted, by a restart say.
static REPLACING: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Mutex::default);

/// A record's place in [`REPLACING`], given up when dropped.
struct Replacing(i64);

impl Replacing {
    fn new(id: i64) -> Self {
        crate::sync::lock(&REPLACING).insert(id);
        Self(id)
    }
}

impl Drop for Replacing {
    fn drop(&mut self) {
        crate::sync::lock(&REPLACING).remove(&self.0);
    }
}

/// The Sonarr servers whose imports are due a check: synced, with a rule.
fn due_servers(settings: &Settings) -> Vec<Value> {
    let marks = crate::sync::lock(&WATERMARKS);
    settings
        .get("/sonarr")
        .and_then(Value::as_array)
        .map(|servers| {
            servers
                .iter()
                .filter(|s| truthy(s.get("syncEnabled")) && server_has_rule(s))
                .filter(|s| {
                    s.get("id").and_then(Value::as_i64).is_some_and(|id| {
                        marks
                            .get(&id)
                            .is_none_or(|(at, _)| at.elapsed() >= INTERVAL)
                    })
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// Checks every due Sonarr server's recent imports; run with each
/// download poll. A server that fails is logged and asked again next time
/// from the same point.
pub async fn check_servers(state: &Arc<AppState>, settings: &Arc<Settings>) {
    if let Err(e) = release_interrupted(&state.db).await {
        tracing::warn!(
            label = "Track Check",
            errorMessage = %format!("{e:#}"),
            "Unable to look for interrupted file replacements"
        );
    }
    for server in due_servers(settings) {
        let Some(id) = server.get("id").and_then(Value::as_i64) else {
            continue;
        };
        let since = crate::sync::lock(&WATERMARKS).get(&id).map_or_else(
            || crate::clock::now_millis() - FIRST_LOOKBACK_MS,
            |(_, s)| *s,
        );
        let started = crate::clock::now_millis();
        let next = match check_server(state, settings, &server, since).await {
            Ok(()) => started - OVERLAP_MS,
            Err(e) => {
                tracing::warn!(
                    label = "Track Check",
                    errorMessage = %format!("{e:#}"),
                    "Unable to check the tracks of imports on Sonarr server: {}",
                    crate::media::js_string(server.get("name"))
                );
                since
            }
        };
        crate::sync::lock(&WATERMARKS).insert(id, (Instant::now(), next));
    }
}

/// A Sonarr history record's `data` value, whatever the key's case.
fn data_text<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    let data = record.get("data")?.as_object()?;
    data.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .and_then(|(_, v)| v.as_str())
}

/// An import record's episode file id.
fn imported_file_id(record: &Value) -> Option<i64> {
    data_text(record, "fileId")?.parse().ok()
}

/// Whether a history record is an import (v3 and v5 name the type; a
/// number is accepted too).
fn is_import(record: &Value) -> bool {
    match record.get("eventType") {
        Some(Value::String(t)) => t.eq_ignore_ascii_case("downloadFolderImported"),
        Some(Value::Number(n)) => n.as_i64() == Some(IMPORTED),
        _ => false,
    }
}

/// The Foreseerr media a Sonarr series is mapped to on this server:
/// `(id, tmdbId)`.
async fn mapped_media(
    db: &Db,
    server_id: i64,
    series_id: i64,
    named: bool,
) -> Result<Option<(i64, i64)>> {
    let sql = if named {
        r#"SELECT CAST(m."id" AS BIGINT) AS "id", CAST(m."tmdbId" AS BIGINT) AS "tmdbId" FROM "media" m INNER JOIN "media_service_status" s ON s."mediaId" = m."id" WHERE m."mediaType" = 'tv' AND s."serviceId" = ?1 AND s."externalServiceId" = ?2 ORDER BY m."id" LIMIT 1"#
    } else {
        r#"SELECT CAST("id" AS BIGINT) AS "id", CAST("tmdbId" AS BIGINT) AS "tmdbId" FROM "media" WHERE "mediaType" = 'tv' AND (("serviceId" = ?1 AND "externalServiceId" = ?2) OR ("serviceId4k" = ?1 AND "externalServiceId4k" = ?2)) ORDER BY "id" LIMIT 1"#
    };
    let rows = db
        .rows(sql, &[Bind::Int(server_id), Bind::Int(series_id)])
        .await?;
    Ok(rows.first().and_then(|r| {
        Some((
            r.get("id").and_then(Value::as_i64)?,
            r.get("tmdbId").and_then(Value::as_i64)?,
        ))
    }))
}

/// Whether a file already has a record (in any state: a kept file isn't
/// flagged again).
async fn recorded(db: &Db, server_id: i64, file_id: i64) -> Result<bool> {
    Ok(db
        .scalar(
            r#"SELECT COUNT(*) FROM "servarr_intervention" WHERE "serviceId" = ?1 AND "episodeFileId" = ?2 AND "kind" = 'tracks'"#,
            &[Bind::Int(server_id), Bind::Int(file_id)],
        )
        .await?
        > 0)
}

/// One import that lacks a required language.
struct Finding<'a> {
    server: &'a Value,
    server_id: i64,
    series_id: i64,
    media: (i64, i64),
    file_id: i64,
    record: &'a Value,
    release_title: String,
    messages: Vec<String>,
}

async fn insert(db: &Db, f: Finding<'_>) -> Result<()> {
    let now = Utc::now();
    db.execute(
        &format!(
            r#"INSERT INTO "servarr_intervention" ("serviceType", "serviceId", "serviceName", "is4k", "queueId", "downloadId", "externalServiceId", "mediaId", "tmdbId", "mediaType", "releaseTitle", "warningMessages", "manualImportCapable", "state", "firstSeenAt", "cleanupDeadlineAt", "kind", "episodeFileId", "historyId") VALUES ('sonarr', ?1, ?2, ?3, 0, ?4, ?5, ?6, ?7, 'tv', ?8, ?9, ?10, 'active', {}, {}, 'tracks', ?13, ?14)"#,
            date_param(db, 11),
            date_param(db, 12)
        ),
        &[
            Bind::Int(f.server_id),
            Bind::Text(crate::media::js_string(f.server.get("name")).into_owned()),
            Bind::Bool(truthy(f.server.get("is4k"))),
            Bind::OptText(
                f.record
                    .get("downloadId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            ),
            Bind::Int(f.series_id),
            Bind::Int(f.media.0),
            Bind::Int(f.media.1),
            Bind::Text(f.release_title),
            Bind::Text(Value::from(f.messages).to_string()),
            Bind::Bool(false),
            date_bind(db, &now),
            date_bind(db, &now),
            Bind::Int(f.file_id),
            Bind::OptInt(f.record.get("id").and_then(Value::as_i64)),
        ],
    )
    .await?;
    Ok(())
}

/// The name a file is shown by: the release it came from, else its path
/// in the series folder.
fn release_title(file: &Value, record: &Value) -> String {
    [
        file.get("sceneName"),
        record.get("sourceTitle"),
        file.get("relativePath"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find(|s| !s.is_empty())
    .unwrap_or("")
    .to_owned()
}

/// One server's imports since `since` (Unix ms), and the end of records
/// whose file is gone.
async fn check_server(
    state: &Arc<AppState>,
    settings: &Settings,
    server: &Value,
    since: i64,
) -> Result<()> {
    let server_id = server
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow!("a Sonarr server without an id"))?;
    let timeout = crate::servarr::api_timeout(settings);
    let client = &state.servarr;
    let history = client
        .call(
            server,
            Method::GET,
            "/history/since",
            &[
                ("date", Utc::from_unix_millis(since).iso_string()),
                ("eventType", IMPORTED.to_string()),
            ],
            None,
            timeout,
        )
        .await?;
    let mut series: HashMap<i64, Option<Value>> = HashMap::new();
    let mut seen: Vec<i64> = Vec::new();
    for record in history
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| is_import(r))
    {
        let (Some(file_id), Some(series_id)) = (
            imported_file_id(record),
            record.get("seriesId").and_then(Value::as_i64),
        ) else {
            continue;
        };
        if seen.contains(&file_id) {
            continue;
        }
        seen.push(file_id);
        let Some(media) = mapped_media(&state.db, server_id, series_id, opted_in(server)).await?
        else {
            continue;
        };
        if recorded(&state.db, server_id, file_id).await? {
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(slot) = series.entry(series_id) {
            let found = match client
                .call(
                    server,
                    Method::GET,
                    &format!("/series/{series_id}"),
                    &[],
                    None,
                    timeout,
                )
                .await
            {
                Ok(s) => Some(s),
                Err(e) if http_status(&e) == Some(404) => None,
                Err(e) => return Err(e),
            };
            slot.insert(found);
        }
        let Some(Some(show)) = series.get(&series_id) else {
            continue;
        };
        let anime = show.get("seriesType").and_then(Value::as_str) == Some("anime");
        let rule = rule_for(server, anime);
        if rule.is_empty() {
            continue;
        }
        let file = match client
            .call(
                server,
                Method::GET,
                &format!("/episodefile/{file_id}"),
                &[],
                None,
                timeout,
            )
            .await
        {
            Ok(f) => f,
            // Replaced or deleted since.
            Err(e) if http_status(&e) == Some(404) => continue,
            Err(e) => return Err(e),
        };
        let Some(tracks) = file_tracks(&file) else {
            continue;
        };
        let Some(lacking) = missing(&rule, &tracks) else {
            continue;
        };
        let messages = messages(&lacking, &tracks);
        tracing::info!(
            label = "Track Check",
            "{} lacks required tracks: {}",
            release_title(&file, record),
            messages.join("; ")
        );
        insert(
            &state.db,
            Finding {
                server,
                server_id,
                series_id,
                media,
                file_id,
                record,
                release_title: release_title(&file, record),
                messages,
            },
        )
        .await?;
    }
    resolve_gone(state, settings, server, server_id, timeout).await
}

/// Records left `rejecting` by a replace that was interrupted wait for a
/// decision again. `actedByUserId` stays, so [`resolve_gone`] finishes the
/// replace when the file was deleted already, but not after
/// [`INTERRUPTED_MS`].
async fn release_interrupted(db: &Db) -> Result<()> {
    let rows = db
        .rows(
            r#"SELECT CAST("id" AS BIGINT) AS "id" FROM "servarr_intervention" WHERE "kind" = 'tracks' AND "state" = 'rejecting'"#,
            &[],
        )
        .await?;
    let before = Utc::from_unix_millis(crate::clock::now_millis() - INTERRUPTED_MS);
    let release = format!(
        r#"UPDATE "servarr_intervention" SET "state" = 'active', "cleanupError" = ?1, "actedByUserId" = CASE WHEN "updatedAt" < {} THEN NULL ELSE "actedByUserId" END, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2 AND "state" = 'rejecting'"#,
        date_param(db, 3)
    );
    for id in rows
        .iter()
        .filter_map(|r| r.get("id").and_then(Value::as_i64))
    {
        if crate::sync::lock(&REPLACING).contains(&id) {
            continue;
        }
        db.execute(
            &release,
            &[
                Bind::Text(String::from("Replacing the file was interrupted.")),
                Bind::Int(id),
                date_bind(db, &before),
            ],
        )
        .await?;
    }
    Ok(())
}

/// Active records whose file Sonarr no longer has (upgraded or deleted)
/// are resolved as disappeared. When a replace got as far as deleting the
/// file, its episodes are searched first. A replace whose file is still
/// there after [`DELETE_GRACE_MS`] never deleted it, so it is forgotten:
/// whoever deletes the file later doesn't want it back.
async fn resolve_gone(
    state: &Arc<AppState>,
    settings: &Settings,
    server: &Value,
    server_id: i64,
    timeout: Option<Duration>,
) -> Result<()> {
    let rows = state
        .db
        .rows(
            r#"SELECT CAST("id" AS BIGINT) AS "id", CAST("episodeFileId" AS BIGINT) AS "episodeFileId" FROM "servarr_intervention" WHERE "serviceId" = ?1 AND "kind" = 'tracks' AND "state" = 'active' ORDER BY "id""#,
            &[Bind::Int(server_id)],
        )
        .await?;
    for row in rows {
        let (Some(id), Some(file_id)) = (
            row.get("id").and_then(Value::as_i64),
            row.get("episodeFileId").and_then(Value::as_i64),
        ) else {
            continue;
        };
        match state
            .servarr
            .call(
                server,
                Method::GET,
                &format!("/episodefile/{file_id}"),
                &[],
                None,
                timeout,
            )
            .await
        {
            Err(e) if http_status(&e) == Some(404) => {
                let Some(mut record) = load(&state.db, id).await? else {
                    continue;
                };
                if let Some(user_id) = record.acted_by_user_id {
                    match carry_out(state, settings, &mut record, user_id).await? {
                        // Its episodes have other files, or left Sonarr.
                        Some(Err(ReplaceError::Gone)) => {}
                        None
                        | Some(
                            Ok(()) | Err(ReplaceError::NotDeleted(_) | ReplaceError::Unfinished(_)),
                        ) => {
                            continue;
                        }
                    }
                }
                let now = Utc::now();
                record.state = String::from("resolved");
                record.resolution = Some(String::from("disappeared"));
                record.cleanup_error = None;
                record.resolved_at = Some(now.iso_string());
                save(&state.db, &record, Some(&now)).await?;
            }
            Ok(_) => {
                let before = Utc::from_unix_millis(crate::clock::now_millis() - DELETE_GRACE_MS);
                state
                    .db
                    .execute(
                        &format!(
                            r#"UPDATE "servarr_intervention" SET "actedByUserId" = NULL WHERE "id" = ?1 AND "state" = 'active' AND "actedByUserId" IS NOT NULL AND "updatedAt" < {}"#,
                            date_param(&state.db, 2)
                        ),
                        &[Bind::Int(id), date_bind(&state.db, &before)],
                    )
                    .await?;
            }
            Err(_) => {}
        }
    }
    Ok(())
}

macro_rules! try_forward {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(why) => return Outcome::forward(why),
        }
    };
}

/// The active `tracks` record a route acts on, or the answer.
async fn active_record(ctx: &Ready<'_>, id: i64) -> Result<Intervention, Outcome> {
    let record = load(&ctx.state.db, id)
        .await
        .map_err(|e| ctx.error(500, &format!("{e:#}")))?;
    let Some(record) = record.filter(|r| r.kind == TRACKS) else {
        return Err(ctx.error(404, "Intervention not found."));
    };
    if record.state != "active" {
        return Err(ctx.error(409, "This file is no longer waiting for a decision."));
    }
    Ok(record)
}

/// `POST /servarr/interventions/{id}/keep`: the file stays.
fn keep<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.no_query());
        let user = try_forward!(ctx.authenticated(MANAGE_REQUESTS));
        let id = try_forward!(ctx.path_id(1));
        let mut record = match active_record(ctx, id).await {
            Ok(r) => r,
            Err(answer) => return answer,
        };
        let now = Utc::now();
        record.state = String::from("resolved");
        record.resolution = Some(String::from("kept"));
        record.acted_by_user_id = Some(user.id);
        record.cleanup_error = None;
        record.resolved_at = Some(now.iso_string());
        if let Err(e) = save(&ctx.state.db, &record, Some(&now)).await {
            return ctx.error(500, &format!("{e:#}"));
        }
        ctx.json(&Value::Object(public_json(&record)))
    })
}

/// `POST /servarr/interventions/{id}/replace`: the file is deleted, the
/// release it came from blocklisted, and the episodes searched again.
fn replace<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.no_query());
        let user = try_forward!(ctx.authenticated(MANAGE_REQUESTS));
        let id = try_forward!(ctx.path_id(1));
        let mut record = match active_record(ctx, id).await {
            Ok(r) => r,
            Err(answer) => return answer,
        };
        match carry_out(ctx.state, &ctx.settings, &mut record, user.id).await {
            Ok(None) => ctx.error(409, "This file is already being replaced."),
            Ok(Some(Ok(()))) => ctx.json(&Value::Object(public_json(&record))),
            Ok(Some(Err(e))) => ctx.error(502, &e.message()),
            Err(e) => ctx.error(500, &format!("{e:#}")),
        }
    })
}

/// Why a replace didn't finish.
enum ReplaceError {
    /// Nothing was deleted.
    NotDeleted(anyhow::Error),
    /// Sonarr was asked to delete the file, and maybe did.
    Unfinished(anyhow::Error),
    /// The file is gone and no episode waits for a new one.
    Gone,
}

impl ReplaceError {
    fn message(&self) -> String {
        match self {
            Self::NotDeleted(e) | Self::Unfinished(e) => format!("{e:#}"),
            Self::Gone => String::from("Sonarr no longer has this file."),
        }
    }
}

/// Claims an active record, replaces its file and saves how that went;
/// `None` when the record isn't active anymore. After a failure it is
/// active again, and keeps `actedByUserId` when the file may be deleted:
/// Replace, or the next check, then goes on from there.
async fn carry_out(
    state: &AppState,
    settings: &Settings,
    record: &mut Intervention,
    user_id: i64,
) -> Result<Option<Result<(), ReplaceError>>> {
    let db = &state.db;
    let _replacing = Replacing::new(record.id);
    let claimed = db
        .execute(
            r#"UPDATE "servarr_intervention" SET "state" = 'rejecting', "cleanupError" = NULL, "actedByUserId" = ?1, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2 AND "state" = 'active'"#,
            &[Bind::Int(user_id), Bind::Int(record.id)],
        )
        .await?;
    if claimed == 0 {
        return Ok(None);
    }
    let outcome = replace_file(state, settings, record).await;
    let now = Utc::now();
    let earlier = record.acted_by_user_id.replace(user_id);
    let resolved_at = match &outcome {
        Ok(()) => {
            record.state = String::from("resolved");
            record.resolution = Some(String::from("replaced"));
            record.cleanup_error = None;
            record.resolved_at = Some(now.iso_string());
            Some(&now)
        }
        Err(e) => {
            let message = e.message();
            tracing::error!(
                "Unable to replace the file of Servarr intervention {}: {message}",
                record.id
            );
            record.state = String::from("active");
            record.cleanup_error = Some(js_slice(&message, 2000));
            if !matches!(e, ReplaceError::Unfinished(_)) {
                record.acted_by_user_id = earlier;
            }
            None
        }
    };
    save(db, record, resolved_at).await?;
    Ok(Some(outcome))
}

/// The Sonarr side of a replace.
///
/// 1. The file's episodes are read, then the file is deleted.
/// 2. The import is marked failed, which blocklists the release it came
///    from (Sonarr finds the grab by its download id).
/// 3. Episodes that were monitored are monitored again: deleting a file
///    unmonitors its episodes when Sonarr's "Unmonitor Deleted Episodes"
///    is on.
/// 4. Watch-ahead episodes the request had completed wait for the new
///    file again, so the watch-ahead sync doesn't let them go.
/// 5. The episodes are searched, unless the server prevents searches.
///
/// Once the file is deleted a step that fails doesn't stop the later ones.
/// A record someone replaced before (`actedByUserId`) whose file is gone
/// goes on with the episodes the file was imported for.
async fn replace_file(
    state: &AppState,
    settings: &Settings,
    record: &Intervention,
) -> Result<(), ReplaceError> {
    let server = settings
        .get("/sonarr")
        .and_then(Value::as_array)
        .and_then(|servers| {
            servers.iter().find(|s| {
                s.get("id").and_then(Value::as_i64) == Some(record.service_id)
                    && truthy(s.get("syncEnabled"))
            })
        })
        .cloned()
        .ok_or_else(|| {
            ReplaceError::NotDeleted(anyhow!("The mapped Sonarr server is disabled or missing."))
        })?;
    let file_id = record
        .episode_file_id
        .ok_or_else(|| ReplaceError::NotDeleted(anyhow!("The record names no file.")))?;
    let timeout = crate::servarr::api_timeout(settings);
    let client = &state.servarr;
    let episodes = client
        .call(
            &server,
            Method::GET,
            "/episode",
            &[
                ("seriesId", record.external_service_id.to_string()),
                ("episodeFileId", file_id.to_string()),
            ],
            None,
            timeout,
        )
        .await
        .map_err(ReplaceError::NotDeleted)?;
    let mut episodes: Vec<Value> = episodes
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e.get("episodeFileId").and_then(Value::as_i64) == Some(file_id))
        .cloned()
        .collect();
    let mut resumed = false;
    match client
        .call(
            &server,
            Method::DELETE,
            &format!("/episodefile/{file_id}"),
            &[],
            None,
            timeout,
        )
        .await
    {
        Ok(_) => {}
        Err(e) if http_status(&e) == Some(404) => {
            if record.acted_by_user_id.is_some() {
                resumed = true;
                episodes = waiting_episodes(state, &server, record, file_id, timeout)
                    .await
                    .map_err(ReplaceError::Unfinished)?;
            }
            if !resumed || episodes.is_empty() {
                return Err(ReplaceError::Gone);
            }
        }
        // A delete that timed out may still go through.
        Err(e) => return Err(ReplaceError::Unfinished(e)),
    }
    if let Some(history_id) = record.history_id {
        // A manual import has no grab to blocklist.
        if let Err(e) = client
            .call(
                &server,
                Method::POST,
                &format!("/history/failed/{history_id}"),
                &[],
                None,
                timeout,
            )
            .await
        {
            tracing::warn!(
                label = "Track Check",
                errorMessage = %format!("{e:#}"),
                "Sonarr couldn't blocklist the release of {}",
                record.release_title
            );
        }
    }
    let ids = |pick: &dyn Fn(&Value) -> bool| -> Vec<Value> {
        episodes
            .iter()
            .filter(|e| pick(e))
            .filter_map(|e| e.get("id").cloned())
            .collect()
    };
    let mut failed: Option<anyhow::Error> = None;
    // Once the file is gone nothing tells which were monitored before.
    let monitored = ids(&|e| resumed || truthy(e.get("monitored")));
    if !monitored.is_empty() {
        let answer = client
            .call(
                &server,
                Method::PUT,
                "/episode/monitor",
                &[],
                Some(&json!({"episodeIds": monitored, "monitored": true})),
                timeout,
            )
            .await;
        failed = answer.err();
    }
    let tvdb_ids: Vec<i64> = episodes
        .iter()
        .filter_map(|e| e.get("tvdbId").and_then(Value::as_i64))
        .filter(|id| *id > 0)
        .collect();
    // Named versions only take season requests. Their file replacement
    // must never reopen the original copy's Watch Ahead episodes.
    if !opted_in(&server) {
        if let Err(e) = reopen_watch_ahead(&state.db, record, &tvdb_ids).await {
            failed.get_or_insert(e);
        }
    }
    let wanted = ids(&|_| true);
    if !truthy(server.get("preventSearch")) && !wanted.is_empty() {
        let mut body = Map::new();
        body.insert(String::from("name"), Value::from("EpisodeSearch"));
        body.insert(String::from("episodeIds"), Value::Array(wanted));
        let answer = client
            .call(
                &server,
                Method::POST,
                "/command",
                &[],
                Some(&Value::Object(body)),
                timeout,
            )
            .await;
        if let Err(e) = answer {
            failed.get_or_insert(e);
        }
    }
    failed.map_or(Ok(()), |e| Err(ReplaceError::Unfinished(e)))
}

/// The episodes a deleted file was imported for that have no other file
/// since, from Sonarr's import history of the series.
async fn waiting_episodes(
    state: &AppState,
    server: &Value,
    record: &Intervention,
    file_id: i64,
    timeout: Option<Duration>,
) -> Result<Vec<Value>> {
    let series_id = record.external_service_id.to_string();
    let get = |path: &'static str, query: Vec<(&'static str, String)>| async move {
        state
            .servarr
            .call(server, Method::GET, path, &query, None, timeout)
            .await
    };
    let history = get(
        "/history/series",
        vec![
            ("seriesId", series_id.clone()),
            ("eventType", IMPORTED.to_string()),
        ],
    )
    .await?;
    let imported: Vec<i64> = history
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| is_import(r) && imported_file_id(r) == Some(file_id))
        .filter_map(|r| r.get("episodeId").and_then(Value::as_i64))
        .collect();
    let episodes = get("/episode", vec![("seriesId", series_id)]).await?;
    Ok(episodes
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| {
            !truthy(e.get("hasFile"))
                && e.get("id")
                    .and_then(Value::as_i64)
                    .is_some_and(|id| imported.contains(&id))
        })
        .cloned()
        .collect())
}

/// Watch-ahead children of the media's requests on this quality that were
/// completed by the deleted file: approved again, waiting for its
/// replacement (`monitoredAt` stays, so they aren't monitored twice).
async fn reopen_watch_ahead(db: &Db, record: &Intervention, tvdb_ids: &[i64]) -> Result<()> {
    if tvdb_ids.is_empty() {
        return Ok(());
    }
    let list = tvdb_ids
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    db.execute(
        &format!(
            r#"UPDATE "episode_request" SET "status" = 2, "updatedAt" = CURRENT_TIMESTAMP WHERE "status" = 5 AND "tvdbId" IN ({list}) AND "requestId" IN (SELECT r."id" FROM "media_request" r WHERE r."mediaId" = ?1 AND {})"#,
            Slot::quality(record.is4k).sql("r")
        ),
        &[Bind::Int(record.media_id)],
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_import_records() {
        let v3 = json!({"id": 9, "eventType": "downloadFolderImported", "seriesId": 4, "data": {"fileId": "77"}});
        assert!(is_import(&v3));
        assert_eq!(imported_file_id(&v3), Some(77));
        let upper = json!({"eventType": 3, "data": {"FileId": "5"}});
        assert!(is_import(&upper));
        assert_eq!(imported_file_id(&upper), Some(5));
        assert!(!is_import(&json!({"eventType": "grabbed"})));
    }

    /// The requests a fake Sonarr fails (method, path).
    type Failing = Arc<Mutex<Vec<(String, String)>>>;

    /// What Sonarr was sent (method, path, body).
    type Writes = Arc<Mutex<Vec<(String, String, Value)>>>;

    /// A Sonarr 4 with one series (7, anime) whose episode 11 (TVDB 101)
    /// was imported from an English dub without subtitles (file 77).
    ///
    /// Requests whose method and path are in `failing` are logged and answer
    /// 500, but the first DELETE of the file deletes it all the same.
    async fn fake_sonarr(failing: Failing) -> Result<(u16, Writes)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let writes: Writes = Arc::default();
        let log = Arc::clone(&writes);
        let mut deleted = false;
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
                let fails = crate::sync::lock(&failing).contains(&(method.clone(), path.clone()));
                let mut status = if fails { "500 Oops" } else { "200 OK" };
                let answer = match (method.as_str(), path.as_str()) {
                    ("GET", "/api") => json!({"current": "v3"}),
                    ("GET" | "DELETE", "/api/v3/episodefile/77") if deleted => {
                        status = "404 Not Found";
                        json!({})
                    }
                    ("GET", "/api/v3/history/series") => json!([
                        {"id": 9, "eventType": "downloadFolderImported", "seriesId": 7, "episodeId": 11,
                         "data": {"fileId": "77"}},
                        {"id": 4, "eventType": "downloadFolderImported", "seriesId": 7, "episodeId": 12,
                         "data": {"fileId": "70"}}
                    ]),
                    ("GET", "/api/v3/episode") if deleted => json!([
                        {"id": 11, "tvdbId": 101, "episodeFileId": 0, "hasFile": false, "monitored": false},
                        {"id": 12, "tvdbId": 102, "episodeFileId": 0, "hasFile": false, "monitored": false}
                    ]),
                    ("GET", "/api/v3/history/since") => json!([
                        {"id": 9, "eventType": "downloadFolderImported", "seriesId": 7, "episodeId": 11,
                         "downloadId": "abc", "sourceTitle": "[Dub] Show - 01", "data": {"fileId": "77"}},
                        {"id": 10, "eventType": "downloadFolderImported", "seriesId": 8, "episodeId": 12,
                         "data": {"fileId": "78"}}
                    ]),
                    ("GET", "/api/v3/series/7") => json!({"id": 7, "seriesType": "anime"}),
                    ("GET", "/api/v3/episodefile/77") => json!({
                        "id": 77, "sceneName": "[Dub] Show - 01",
                        "mediaInfo": {"audioLanguages": "eng", "subtitles": ""}
                    }),
                    ("GET", "/api/v3/episode") => json!([
                        {"id": 11, "tvdbId": 101, "episodeFileId": 77, "monitored": true}
                    ]),
                    _ => {
                        deleted |= method == "DELETE";
                        let body = serde_json::from_str(body).unwrap_or(Value::Null);
                        crate::sync::lock(&log).push((method, path, body));
                        json!({})
                    }
                };
                let answer = answer.to_string();
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                stream.write_all(reply.as_bytes()).await.ok();
            }
        });
        Ok((port, writes))
    }

    #[tokio::test]
    async fn flags_then_replaces_a_dub_without_subtitles() -> Result<()> {
        check_dub(false).await?;
        check_dub(true).await
    }

    async fn check_dub(named: bool) -> Result<()> {
        use crate::dbtx::scratch;
        let scratch = scratch::sqlite(if named {
            "trackcheck-named"
        } else {
            "trackcheck"
        })
        .await?;
        let db = &scratch.db;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (1, 'owner@example.test', '', 2)"#,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "serviceId", "externalServiceId") VALUES (1, 'tv', 55, 3, 1, 7)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "episodeSelectionType") VALUES (1, 2, 'tv', 1, 1, 'watchAhead')"#,
                r#"INSERT INTO "episode_request" ("id", "tvdbId", "seasonNumber", "episodeNumber", "status", "requestId") VALUES (1, 101, 1, 1, 5, 1), (2, 102, 1, 2, 5, 1)"#,
            ],
        )
        .await?;
        if named {
            scratch::run(db, &[
                r#"UPDATE "media" SET "serviceId" = 0 WHERE "id" = 1"#,
                r#"INSERT INTO "media_service_status" ("mediaId","serviceId","externalServiceId","status") VALUES (1,1,7,5)"#,
            ]).await?;
        }
        let (port, writes) = fake_sonarr(Failing::default()).await?;
        let server = json!({
            "id": 1, "name": "Sonarr", "hostname": "127.0.0.1", "port": port, "apiKey": "k",
            "useSsl": false, "baseUrl": "", "syncEnabled": true, "is4k": false,
            "buttonLabel": named.then_some("Dub"),
            "animeRequiredAudioLanguages": ["jpn"], "animeRequiredSubtitleLanguages": ["eng"]
        });
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-trackcheck-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), "{}")?;
        let state = Arc::new(AppState::for_tests(db.clone(), &dir)?);
        let settings = Settings::from_file_value(json!({"sonarr": [server.clone()]}), None)?;

        // Twice: the second check finds the file recorded. Series 8 isn't
        // mapped, so its import is never read.
        for _ in 0..2 {
            check_server(&state, &settings, &server, 0).await?;
        }
        let rows = db
            .rows(
                r#"SELECT CAST("id" AS BIGINT) AS "id" FROM "servarr_intervention""#,
                &[],
            )
            .await?;
        assert_eq!(rows.len(), 1, "one record");
        let id = rows
            .first()
            .and_then(|r| r.get("id"))
            .and_then(Value::as_i64)
            .unwrap_or_default();
        let record = load(db, id).await?.ok_or_else(|| anyhow!("record"))?;
        assert_eq!(record.kind, TRACKS);
        assert_eq!(record.episode_file_id, Some(77));
        assert_eq!(record.history_id, Some(9));
        assert_eq!(record.release_title, json!("[Dub] Show - 01"));
        assert_eq!(
            record.warning_messages,
            json!([
                "No Japanese audio (audio: English)",
                "No English subtitles (subtitles: none)"
            ])
        );
        assert!(
            crate::sync::lock(&writes).is_empty(),
            "the check only reads"
        );

        replace_file(&state, &settings, &record)
            .await
            .map_err(|e| anyhow!(e.message()))?;
        let sent: Vec<(String, String, Value)> = crate::sync::lock(&writes).clone();
        assert_eq!(
            sent,
            vec![
                (
                    String::from("DELETE"),
                    String::from("/api/v3/episodefile/77"),
                    Value::Null
                ),
                (
                    String::from("POST"),
                    String::from("/api/v3/history/failed/9"),
                    Value::Null
                ),
                (
                    String::from("PUT"),
                    String::from("/api/v3/episode/monitor"),
                    json!({"episodeIds": [11], "monitored": true})
                ),
                (
                    String::from("POST"),
                    String::from("/api/v3/command"),
                    json!({"name": "EpisodeSearch", "episodeIds": [11]})
                ),
            ]
        );
        let statuses = db
            .rows(
                r#"SELECT CAST("status" AS BIGINT) AS "status" FROM "episode_request" ORDER BY "id""#,
                &[],
            )
            .await?;
        let statuses: Vec<Option<i64>> = statuses
            .iter()
            .map(|r| r.get("status").and_then(Value::as_i64))
            .collect();
        assert_eq!(
            statuses,
            vec![Some(if named { 5 } else { 2 }), Some(5)],
            "only replacement of the original reopens episode 101"
        );
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    /// A `tracks` record about file 77 in `state`, acted on by user 1 or
    /// nobody, and its completed watch-ahead child. Every test has its own
    /// id, as [`REPLACING`] is shared.
    async fn seed_record(db: &Db, id: i64, state: &str, acted: bool) -> Result<()> {
        let user = if acted { "1" } else { "NULL" };
        crate::dbtx::scratch::run(
            db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (1, 'owner@example.test', '', 2)"#,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "serviceId", "externalServiceId") VALUES (1, 'tv', 55, 3, 1, 7)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "episodeSelectionType") VALUES (1, 2, 'tv', 1, 1, 'watchAhead')"#,
                r#"INSERT INTO "episode_request" ("id", "tvdbId", "seasonNumber", "episodeNumber", "status", "requestId") VALUES (1, 101, 1, 1, 5, 1)"#,
                &format!(
                    r#"INSERT INTO "servarr_intervention" ("id", "serviceType", "serviceId", "serviceName", "is4k", "queueId", "externalServiceId", "mediaId", "tmdbId", "mediaType", "releaseTitle", "warningMessages", "manualImportCapable", "state", "actedByUserId", "firstSeenAt", "cleanupDeadlineAt", "kind", "episodeFileId", "historyId") VALUES ({id}, 'sonarr', 1, 'Sonarr', 0, 0, 7, 1, 55, 'tv', 'Show - 01', '[]', 0, '{state}', {user}, '2026-12-01 00:00:00', '2026-12-01 00:00:00', 'tracks', 77, 9)"#
                ),
            ],
        )
        .await
    }

    fn sonarr_at(port: u16) -> Value {
        json!({
            "id": 1, "name": "Sonarr", "hostname": "127.0.0.1", "port": port, "apiKey": "k",
            "useSsl": false, "baseUrl": "", "syncEnabled": true, "is4k": false,
            "requiredAudioLanguages": ["jpn"]
        })
    }

    fn request(method: &str, path: &str) -> (String, String) {
        (method.to_owned(), format!("/api/v3{path}"))
    }

    fn sent(writes: &Writes) -> Vec<(String, String)> {
        crate::sync::lock(writes)
            .drain(..)
            .map(|(method, path, _)| (method, path))
            .collect()
    }

    /// The status of the watch-ahead child, 2 while it waits for a file.
    async fn child_status(db: &Db) -> Result<i64> {
        db.scalar(r#"SELECT "status" FROM "episode_request""#, &[])
            .await
    }

    #[tokio::test]
    async fn a_replace_that_failed_after_the_delete_is_finished() -> Result<()> {
        let scratch = crate::dbtx::scratch::sqlite("trackcheck-unfinished").await?;
        let db = &scratch.db;
        seed_record(db, 9001, "active", false).await?;
        let failing: Failing = Arc::new(Mutex::new(vec![
            request("DELETE", "/episodefile/77"),
            request("POST", "/command"),
        ]));
        let (port, writes) = fake_sonarr(Arc::clone(&failing)).await?;
        let server = sonarr_at(port);
        let kit = crate::routes::testkit::Kit::new(
            "trackcheck-unfinished",
            db.clone(),
            json!({"sonarr": [server.clone()]}),
        )?;
        let press_replace = || {
            kit.call(
                replace,
                (Method::POST, "/api/v1/servarr/interventions/9001/replace"),
                Some((1, 2)),
                None,
            )
        };

        // Sonarr deletes the file but answers with an error.
        assert_eq!(press_replace().await?.0, 502, "the delete failed");
        assert_eq!(sent(&writes), [request("DELETE", "/episodefile/77")]);

        // Pressed again: the file is gone, and the search fails.
        assert_eq!(press_replace().await?.0, 502, "the search failed");
        assert_eq!(
            sent(&writes),
            [
                request("POST", "/history/failed/9"),
                request("PUT", "/episode/monitor"),
                request("POST", "/command"),
            ]
        );
        assert_eq!(child_status(db).await?, 2, "the child waits for a file");
        let record = load(db, 9001).await?.ok_or_else(|| anyhow!("record"))?;
        assert_eq!(record.state, "active", "it can be tried again");

        // The next check finishes it instead of closing it as disappeared.
        crate::sync::lock(&failing).clear();
        resolve_gone(&kit.state, &kit.settings, &server, 1, None).await?;
        assert_eq!(
            crate::sync::lock(&writes).last().cloned(),
            Some((
                String::from("POST"),
                String::from("/api/v3/command"),
                json!({"name": "EpisodeSearch", "episodeIds": [11]})
            )),
            "only the episode the file was for"
        );
        let record = load(db, 9001).await?.ok_or_else(|| anyhow!("record"))?;
        assert_eq!(record.resolution.as_deref(), Some("replaced"));
        assert_eq!(record.cleanup_error, None);
        Ok(())
    }

    #[tokio::test]
    async fn an_interrupted_replace_is_finished() -> Result<()> {
        let scratch = crate::dbtx::scratch::sqlite("trackcheck-interrupted").await?;
        let db = &scratch.db;
        seed_record(db, 9002, "rejecting", true).await?;
        let (port, writes) = fake_sonarr(Failing::default()).await?;
        let server = sonarr_at(port);
        let kit = crate::routes::testkit::Kit::new(
            "trackcheck-interrupted",
            db.clone(),
            json!({"sonarr": [server.clone()]}),
        )?;
        let state_now =
            || async { anyhow::Ok(load(db, 9002).await?.map(|r| r.state).unwrap_or_default()) };

        let running = Replacing::new(9002);
        release_interrupted(db).await?;
        assert_eq!(state_now().await?, "rejecting", "still under way");
        drop(running);
        release_interrupted(db).await?;
        assert_eq!(state_now().await?, "active", "nobody works on it");

        resolve_gone(&kit.state, &kit.settings, &server, 1, None).await?;
        assert_eq!(state_now().await?, "active", "its file is still there");
        assert!(sent(&writes).is_empty(), "so nothing is done unasked");

        // The delete it had sent goes through after all.
        kit.state
            .servarr
            .call(&server, Method::DELETE, "/episodefile/77", &[], None, None)
            .await?;
        resolve_gone(&kit.state, &kit.settings, &server, 1, None).await?;
        assert_eq!(state_now().await?, "resolved", "the replace is finished");
        assert_eq!(
            sent(&writes).last(),
            Some(&request("POST", "/command")),
            "with a search"
        );
        assert_eq!(child_status(db).await?, 2, "the child waits for a file");
        Ok(())
    }

    #[tokio::test]
    async fn a_replace_interrupted_long_ago_is_not_finished() -> Result<()> {
        let scratch = crate::dbtx::scratch::sqlite("trackcheck-long-ago").await?;
        let db = &scratch.db;
        seed_record(db, 9006, "rejecting", true).await?;
        crate::dbtx::scratch::run(
            db,
            &[r#"UPDATE "servarr_intervention" SET "updatedAt" = datetime('now', '-3 days')"#],
        )
        .await?;
        let (port, writes) = fake_sonarr(Failing::default()).await?;
        let server = sonarr_at(port);
        let kit = crate::routes::testkit::Kit::new(
            "trackcheck-long-ago",
            db.clone(),
            json!({"sonarr": [server.clone()]}),
        )?;
        // Watched and deleted by a cleanup app meanwhile.
        kit.state
            .servarr
            .call(&server, Method::DELETE, "/episodefile/77", &[], None, None)
            .await?;
        release_interrupted(db).await?;
        resolve_gone(&kit.state, &kit.settings, &server, 1, None).await?;
        let record = load(db, 9006).await?.ok_or_else(|| anyhow!("record"))?;
        assert_eq!(record.resolution.as_deref(), Some("disappeared"));
        assert_eq!(
            sent(&writes),
            [request("DELETE", "/episodefile/77")],
            "nothing is monitored or searched"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_replace_that_deleted_nothing_is_forgotten() -> Result<()> {
        let scratch = crate::dbtx::scratch::sqlite("trackcheck-forgotten").await?;
        let db = &scratch.db;
        seed_record(db, 9004, "active", true).await?;
        crate::dbtx::scratch::run(
            db,
            &[r#"UPDATE "servarr_intervention" SET "updatedAt" = datetime('now', '-61 minutes')"#],
        )
        .await?;
        let (port, writes) = fake_sonarr(Failing::default()).await?;
        let server = sonarr_at(port);
        let kit = crate::routes::testkit::Kit::new(
            "trackcheck-forgotten",
            db.clone(),
            json!({"sonarr": [server.clone()]}),
        )?;
        resolve_gone(&kit.state, &kit.settings, &server, 1, None).await?;
        let record = load(db, 9004).await?.ok_or_else(|| anyhow!("record"))?;
        assert_eq!(record.state, "active", "its file is still there");

        // Watched, then deleted by a cleanup app.
        kit.state
            .servarr
            .call(&server, Method::DELETE, "/episodefile/77", &[], None, None)
            .await?;
        sent(&writes);
        resolve_gone(&kit.state, &kit.settings, &server, 1, None).await?;
        let record = load(db, 9004).await?.ok_or_else(|| anyhow!("record"))?;
        assert_eq!(record.resolution.as_deref(), Some("disappeared"));
        assert!(sent(&writes).is_empty(), "nothing is searched");
        assert_eq!(child_status(db).await?, 5, "the child stays done");
        Ok(())
    }

    #[tokio::test]
    async fn a_file_deleted_by_someone_else_is_not_searched() -> Result<()> {
        let scratch = crate::dbtx::scratch::sqlite("trackcheck-gone").await?;
        let db = &scratch.db;
        seed_record(db, 9003, "active", false).await?;
        let (port, writes) = fake_sonarr(Failing::default()).await?;
        let server = sonarr_at(port);
        let kit = crate::routes::testkit::Kit::new(
            "trackcheck-gone",
            db.clone(),
            json!({"sonarr": [server.clone()]}),
        )?;
        let delete =
            kit.state
                .servarr
                .call(&server, Method::DELETE, "/episodefile/77", &[], None, None);
        delete.await?;
        sent(&writes);
        let (status, _) = kit
            .call(
                replace,
                (Method::POST, "/api/v1/servarr/interventions/9003/replace"),
                Some((1, 2)),
                None,
            )
            .await?;
        assert_eq!(status, 502, "Sonarr no longer has this file");
        resolve_gone(&kit.state, &kit.settings, &server, 1, None).await?;
        let record = load(db, 9003).await?.ok_or_else(|| anyhow!("record"))?;
        assert_eq!(record.resolution.as_deref(), Some("disappeared"));
        assert!(sent(&writes).is_empty(), "nothing is searched");
        Ok(())
    }

    #[test]
    fn release_title_prefers_the_release() {
        let file = json!({"sceneName": "", "relativePath": "Season 1/E01.mkv"});
        assert_eq!(
            release_title(&file, &json!({"sourceTitle": "[Group] Show - 01"})),
            "[Group] Show - 01"
        );
        assert_eq!(release_title(&file, &json!({})), "Season 1/E01.mkv");
    }

    #[tokio::test]
    async fn only_the_deleted_copys_episodes_reopen() -> Result<()> {
        use crate::dbtx::scratch::{self, ints};
        use anyhow::Context as _;

        let scratch = scratch::sqlite("trackcheck-service").await?;
        let db = &scratch.db;
        scratch::run(db, &scratch::PENDING_SEASON_ONE).await?;
        scratch::run(db, &scratch::SERVICE_SEASON_ONE).await?;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "episode_request" ("tvdbId", "seasonNumber", "episodeNumber", "status", "requestId") VALUES (11, 1, 1, 5, 1), (11, 1, 1, 5, 2)"#,
                r#"INSERT INTO "servarr_intervention" ("id", "serviceType", "serviceId", "serviceName", "is4k", "queueId", "externalServiceId", "mediaId", "tmdbId", "mediaType", "releaseTitle", "warningMessages", "manualImportCapable", "state", "firstSeenAt", "cleanupDeadlineAt") VALUES (1, 'sonarr', 0, 'Sonarr', false, 2, 12, 1, 1399, 'tv', 'Release', '[]', false, 'active', '2020-01-01 00:00:00.000', '2020-01-02 00:00:00.000')"#,
            ],
        )
        .await?;
        let record = load(db, 1).await?.context("the intervention")?;
        reopen_watch_ahead(db, &record, &[11]).await?;
        assert_eq!(
            ints(
                db,
                r#"SELECT "status" FROM "episode_request" ORDER BY "requestId""#
            )
            .await?,
            [2, 5],
            "request 2 is for another server's file"
        );
        Ok(())
    }
}
