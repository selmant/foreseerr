//! `/settings/radarr` and `/settings/sonarr` writes and tests
//! (`server/routes/settings/radarr.ts`, `sonarr.ts`).

use axum::http::Method;
use serde_json::{Map, Value};

use super::nodestate::{
    admin, fits, js_key_order, js_strict_eq, json_safe, mutate, nullable, object_body, opt, req,
    Field, NativeFut, Ty,
};
use super::{Outcome, Ready, Table};
use crate::libraryversions::rename_play_version;
use crate::requesttargets;
use crate::servarr::api_timeout;
use crate::serviceslot::{self, button_label, reads_as};
use crate::settings::public::truthy;

/// This module's routes.
pub(super) const ROUTES: &Table = &[
    ("/api/v1/settings/radarr", Method::POST, radarr_create),
    ("/api/v1/settings/radarr/test", Method::POST, radarr_test),
    ("/api/v1/settings/radarr/{id}", Method::PUT, radarr_update),
    (
        "/api/v1/settings/radarr/{id}",
        Method::DELETE,
        radarr_delete,
    ),
    (
        "/api/v1/settings/radarr/{id}/profiles",
        Method::GET,
        radarr_profiles,
    ),
    ("/api/v1/settings/sonarr", Method::POST, sonarr_create),
    ("/api/v1/settings/sonarr/test", Method::POST, sonarr_test),
    ("/api/v1/settings/sonarr/{id}", Method::PUT, sonarr_update),
    (
        "/api/v1/settings/sonarr/{id}",
        Method::DELETE,
        sonarr_delete,
    ),
];

/// `RadarrSettings` in the spec.
const RADARR_FIELDS: [Field; 17] = [
    req("name", Ty::Str),
    req("hostname", Ty::Str),
    req("port", Ty::Num),
    req("apiKey", Ty::Str),
    req("useSsl", Ty::Bool),
    opt("baseUrl", Ty::Str),
    req("activeProfileId", Ty::Num),
    req("activeProfileName", Ty::Str),
    req("activeDirectory", Ty::Str),
    req("is4k", Ty::Bool),
    req("minimumAvailability", Ty::Str),
    req("isDefault", Ty::Bool),
    nullable("buttonLabel", Ty::Str),
    opt("externalUrl", Ty::Str),
    opt("syncEnabled", Ty::Bool),
    opt("preventSearch", Ty::Bool),
    opt("enableInstantRequests", Ty::Bool),
];

/// `SonarrSettings` in the spec.
const SONARR_FIELDS: [Field; 28] = [
    req("name", Ty::Str),
    req("hostname", Ty::Str),
    req("port", Ty::Num),
    req("apiKey", Ty::Str),
    req("useSsl", Ty::Bool),
    opt("baseUrl", Ty::Str),
    req("activeProfileId", Ty::Num),
    req("activeProfileName", Ty::Str),
    req("activeDirectory", Ty::Str),
    opt("activeLanguageProfileId", Ty::Num),
    nullable("activeAnimeProfileId", Ty::Num),
    nullable("activeAnimeLanguageProfileId", Ty::Num),
    nullable("activeAnimeProfileName", Ty::Str),
    nullable("activeAnimeDirectory", Ty::Str),
    nullable("metadataLanguageId", Ty::Num),
    nullable("animeMetadataLanguageId", Ty::Num),
    nullable("requiredAudioLanguages", Ty::StrList),
    nullable("requiredSubtitleLanguages", Ty::StrList),
    nullable("animeRequiredAudioLanguages", Ty::StrList),
    nullable("animeRequiredSubtitleLanguages", Ty::StrList),
    req("is4k", Ty::Bool),
    req("enableSeasonFolders", Ty::Bool),
    req("isDefault", Ty::Bool),
    nullable("buttonLabel", Ty::Str),
    opt("externalUrl", Ty::Str),
    opt("syncEnabled", Ty::Bool),
    opt("preventSearch", Ty::Bool),
    opt("enableInstantRequests", Ty::Bool),
];

/// The test routes' body schema (both servers).
const TEST_FIELDS: [Field; 5] = [
    req("hostname", Ty::Str),
    req("port", Ty::Num),
    req("apiKey", Ty::Str),
    req("useSsl", Ty::Bool),
    opt("baseUrl", Ty::Str),
];

/// Which list of servers a route works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Radarr,
    Sonarr,
}

impl Kind {
    const fn key(self) -> &'static str {
        match self {
            Self::Radarr => "radarr",
            Self::Sonarr => "sonarr",
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Radarr => "Radarr",
            Self::Sonarr => "Sonarr",
        }
    }

    /// The `mediaType` of its titles.
    const fn media_type(self) -> &'static str {
        match self {
            Self::Radarr => "movie",
            Self::Sonarr => "tv",
        }
    }

    const fn fields(self) -> &'static [Field] {
        match self {
            Self::Radarr => &RADARR_FIELDS,
            Self::Sonarr => &SONARR_FIELDS,
        }
    }
}

/// The checked body of a create or update, in JavaScript key order with
/// numbers as JavaScript prints them.
fn server_body(ctx: &Ready<'_>, kind: Kind) -> Result<Map<String, Value>, super::Fallback> {
    admin(ctx)?;
    let body = object_body(ctx)?;
    if !fits(body, kind.fields(), &["id"]) {
        return Err(String::from("a body the validator may reject").into());
    }
    match crate::tmdb::js_numbers(Value::Object(js_key_order(body.clone()))) {
        Value::Object(map) => Ok(map),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Array(_) => {
            Err(String::from("a body that isn't an object").into())
        }
    }
}

/// "If we are setting this as the default, clear any previous defaults for
/// the same type first."
fn clear_defaults(list: &mut [Value], body: &Map<String, Value>) {
    if !truthy(body.get("isDefault")) {
        return;
    }
    for server in list.iter_mut() {
        if js_strict_eq(server.get("is4k"), body.get("is4k")) {
            if let Some(map) = server.as_object_mut() {
                map.insert(String::from("isDefault"), Value::Bool(false));
            }
        }
    }
}

/// Settle the `buttonLabel` of a server being created (`stored` is `None`)
/// or updated, or say why it can't be saved.
///
/// Whether a server has a label is fixed when it is added: its titles are
/// recorded per copy, and moving them between copies could take the
/// original's status or files with them. An update may only rename it, and
/// one that doesn't mention the label (an older client) keeps it.
fn settle_label(body: &mut Map<String, Value>, stored: Option<&Value>) -> Result<(), &'static str> {
    let mentioned = body.contains_key("buttonLabel");
    let given = body
        .get("buttonLabel")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_owned);
    let kept = stored.and_then(button_label).map(str::to_owned);
    let label = match (given, kept) {
        (Some(_), None) if stored.is_some() => {
            return Err("A version name can only be set when adding a server. Delete this server and add it again to give it one.");
        }
        (None, Some(_)) if mentioned => {
            return Err("A version name can be changed but not removed. Delete this server and add it again without one.");
        }
        (given, kept) => given.or(kept),
    };
    let Some(label) = label else {
        body.shift_remove("buttonLabel");
        return Ok(());
    };
    body.insert(String::from("buttonLabel"), Value::from(label));
    if truthy(body.get("isDefault")) {
        return Err("A server with a version name cannot be a default server.");
    }
    if truthy(body.get("is4k")) {
        return Err("A server with a version name cannot be a 4K server.");
    }
    if !truthy(body.get("syncEnabled")) {
        return Err("A server with a version name needs Enable Scan: its status comes from there.");
    }
    Ok(())
}

/// Whether two entries reach the same Radarr or Sonarr: the same address,
/// however it is written, or the same API key (each instance makes its
/// own), which also catches one server under two names.
fn same_instance(a: &Value, b: &Value) -> bool {
    let key = |s: &Value| {
        s.get("apiKey")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let first = key(a);
    same_address(a, b) || (!first.is_empty() && first == key(b))
}

// A reverse proxy may route paths differing only in case to different servers.
fn base_path(server: &Value) -> &str {
    server
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim_matches('/')
}

fn same_address(a: &Value, b: &Value) -> bool {
    let text = |server: &Value, key: &str| {
        server
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let address = |server: &Value| {
        (
            text(server, "hostname").to_lowercase(),
            server.get("port").and_then(Value::as_f64),
            // The Arrs match their URL base without regard to case.
            text(server, "baseUrl").trim_matches('/').to_lowercase(),
        )
    };
    address(a) == address(b)
}

/// Refuse a server that shares its instance with another entry when either
/// has a label: both would hold the same files, so removing one copy would
/// delete the other. `index` is the entry being replaced.
fn refuse_shared_instance(
    kind: Kind,
    list: &[Value],
    index: Option<usize>,
    server: &Value,
) -> Result<(), String> {
    let twin = list.iter().enumerate().find(|(i, other)| {
        Some(*i) != index
            && (button_label(server).is_some() || button_label(other).is_some())
            && same_instance(server, other)
    });
    let Some((_, twin)) = twin else {
        return Ok(());
    };
    let kind = kind.name();
    Err(format!(
        "This {kind} instance (address or API key) is already added as \"{}\". A server with a version name needs its own {kind} instance.",
        twin.get("name").and_then(Value::as_str).unwrap_or("")
    ))
}

/// Refuse a label that reads like another server's of this kind, or like
/// the standard copy's: the name is all that tells the versions of a title
/// apart in the UI and in notifications. `index` is the entry being replaced.
fn refuse_shared_label(list: &[Value], index: Option<usize>, server: &Value) -> Result<(), String> {
    let Some(label) = button_label(server) else {
        return Ok(());
    };
    if reads_as(label) == "standard" {
        return Err(String::from(
            "\"Standard\" is what the normal version is called. Choose another version name.",
        ));
    }
    let twin = list.iter().enumerate().find(|(i, other)| {
        Some(*i) != index && button_label(other).is_some_and(|o| reads_as(o) == reads_as(label))
    });
    let Some((_, twin)) = twin else {
        return Ok(());
    };
    Err(format!(
        "\"{}\" already has the version name \"{label}\". Choose another one.",
        twin.get("name").and_then(Value::as_str).unwrap_or("")
    ))
}

// Persist the handoff with the settings edit. Replaying the SQL is safe
// after a crash, even if only the settings cleanup failed.
const PENDING: &str = "pendingPlayVersionChange";
static LABEL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn finish_label_change(state: &crate::state::AppState) -> anyhow::Result<()> {
    let settings = state.settings.current().await?;
    let Some(change) = settings.data().get(PENDING) else {
        return Ok(());
    };
    let (old, new): (String, Option<String>) = serde_json::from_value(change.clone())?;
    rename_play_version(&state.db, &old, new.as_deref()).await?;
    state
        .settings
        .update(|doc| {
            if let Some(obj) = doc.as_object_mut() {
                obj.remove(PENDING);
            }
        })
        .await
}

async fn finish_change(ctx: &Ready<'_>) -> Result<(), Outcome> {
    finish_label_change(ctx.state).await.map_err(|err| {
        tracing::error!("Updating saved playback choices failed: {err:#}");
        ctx.error(
            500,
            "Unable to update playback choices. Retry to finish the change.",
        )
    })
}

pub(super) async fn label_guard(
    ctx: &Ready<'_>,
) -> Result<tokio::sync::MutexGuard<'static, ()>, Outcome> {
    let guard = LABEL_LOCK.lock().await;
    finish_change(ctx).await?;
    Ok(guard)
}

/// Whether a server of either kind still has this version name. Users choose
/// one name for the films and the series.
fn names_a_server(doc: &Value, label: &str) -> bool {
    ["/radarr", "/sonarr"].iter().any(|section| {
        serviceslot::servers_in(doc, section)
            .iter()
            .filter_map(button_label)
            .any(|other| reads_as(other) == reads_as(label))
    })
}

/// `settings.<kind>.findIndex((r) => r.id === Number(req.params.id))`.
/// `list.findIndex((r) => r.id === Number(req.params.id))`.
fn find_index(list: &[Value], id: i64) -> Option<usize> {
    list.iter()
        .position(|server| server.get("id").and_then(Value::as_i64) == Some(id))
}

/// The id in the path segment `depth` places from the end.
fn path_number(ctx: &Ready<'_>, depth: usize) -> Result<i64, super::Fallback> {
    super::params::path_int(ctx, depth)
}

/// The 404 for an unknown id.
fn not_found(ctx: &Ready<'_>) -> Outcome {
    let mut body = Map::new();
    body.insert(String::from("status"), Value::from("404"));
    body.insert(
        String::from("message"),
        Value::from("Settings instance not found"),
    );
    ctx.json_with(404, &Value::Object(body))
}

/// `settings.<kind>` in the latest settings, when it is a list of objects.
fn server_list(doc: &mut Value, kind: Kind) -> Result<&mut Vec<Value>, Box<Outcome>> {
    doc.get_mut(kind.key())
        .and_then(Value::as_array_mut)
        .filter(|l| l.iter().all(Value::is_object))
        .ok_or_else(|| {
            Box::new(Outcome::forward(format!(
                "settings.{} is not a list of objects",
                kind.key()
            )))
        })
}

/// Where settings.json keeps, per kind, the highest id a labelled server
/// ever had. Written with the first of them.
const LAST_LABELLED: &str = "lastLabelledServerIds";

/// `body` appended to `settings.<kind>` with the next id
/// (`lastItem ? lastItem.id + 1 : 0`): the server as saved.
///
/// Requests and statuses name a labelled server by its id alone, so its id
/// is never used twice: it is above every id in the list and `floor` (the
/// highest one the database still uses), and no later server gets it.
fn append_server(
    doc: &mut Value,
    kind: Kind,
    mut body: Map<String, Value>,
    floor: i64,
) -> Result<Value, Box<Outcome>> {
    let labelled = body.contains_key("buttonLabel");
    let retired = doc
        .get(LAST_LABELLED)
        .and_then(|ids| ids.get(kind.key()))
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    let list = server_list(doc, kind)?;
    let next = match list.last() {
        None => 0,
        Some(final_server) => match final_server.get("id").and_then(Value::as_i64) {
            Some(id) => id + 1,
            None => {
                return Err(Box::new(Outcome::forward(String::from(
                    "the last server's id isn't an integer",
                ))))
            }
        },
    };
    let listed = list
        .iter()
        .filter(|_| labelled)
        .filter_map(|server| server.get("id").and_then(Value::as_i64))
        .max()
        .unwrap_or(-1);
    let id = next.max(floor.max(retired).max(listed).saturating_add(1));
    body.insert(String::from("id"), Value::from(id));
    clear_defaults(list, &body);
    let created = Value::Object(body);
    list.push(created.clone());
    if let (true, Some(doc)) = (labelled, doc.as_object_mut()) {
        let ids = doc
            .entry(LAST_LABELLED)
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(ids) = ids.as_object_mut() {
            ids.insert(kind.key().to_owned(), Value::from(id));
        }
    }
    Ok(created)
}

/// Clear the release calendar of the server that has or had this id. Ids
/// are reused, and the next server's releases would count as changed dates
/// of the last one's. The settings are saved by now, so a failure is only
/// logged.
async fn forget_releases(ctx: &Ready<'_>, kind: Kind, id: i64) {
    if let Err(e) =
        crate::jobs::release_calendar::forget_server(&ctx.state.db, kind.key(), id).await
    {
        tracing::error!(
            "clearing the release calendar of {} server {id} failed: {e:#}",
            kind.key()
        );
    }
}

/// `POST /settings/<kind>`: append with the next id. The id is taken from
/// the latest list under the settings mutation lock, so concurrent adds
/// get distinct ids as they do in Node.
async fn create(ctx: &Ready<'_>, kind: Kind) -> Outcome {
    let mut body = match server_body(ctx, kind) {
        Ok(body) => body,
        Err(why) => return Outcome::forward(why),
    };
    if let Err(why) = settle_label(&mut body, None) {
        return ctx.error(400, why);
    }
    let _labels = match label_guard(ctx).await {
        Ok(guard) => guard,
        Err(outcome) => return outcome,
    };
    let labelled = body.contains_key("buttonLabel");
    let floor = match serviceslot::highest_used_id(&ctx.state.db, kind.media_type(), labelled).await
    {
        Ok(floor) => floor,
        Err(e) => {
            tracing::error!("adding a {} server failed: {e:#}", kind.name());
            return ctx.error(500, "Unable to save settings.");
        }
    };
    let created = mutate(ctx, |doc| {
        let server = Value::Object(body.clone());
        let list = server_list(doc, kind)?;
        refuse_shared_instance(kind, list, None, &server)
            .and_then(|()| refuse_shared_label(list, None, &server))
            .map_err(|why| Box::new(ctx.error(400, &why)))?;
        append_server(doc, kind, body, floor)
    })
    .await;
    match created {
        Ok(created) => {
            if let Some(id) = created.get("id").and_then(Value::as_i64) {
                forget_releases(ctx, kind, id).await;
            }
            ctx.json_with(201, &created)
        }
        Err(outcome) => outcome,
    }
}

/// `PUT /settings/<kind>/{id}`: replace the server, keeping its id.
async fn update(ctx: &Ready<'_>, kind: Kind) -> Outcome {
    let mut body = match server_body(ctx, kind) {
        Ok(body) => body,
        Err(why) => return Outcome::forward(why),
    };
    let id = match path_number(ctx, 0) {
        Ok(id) => id,
        Err(why) => return Outcome::forward(why),
    };
    let _server = serviceslot::write_guard(kind.media_type(), id).await;
    let _labels = match label_guard(ctx).await {
        Ok(guard) => guard,
        Err(outcome) => return outcome,
    };
    let updated = mutate(ctx, |doc| {
        let list = server_list(doc, kind)?;
        let Some(index) = find_index(list, id) else {
            return Err(Box::new(not_found(ctx)));
        };
        settle_label(&mut body, list.get(index)).map_err(|why| Box::new(ctx.error(400, why)))?;
        let old = list.get(index).and_then(button_label).map(str::to_owned);
        clear_defaults(list, &body);
        body.insert(String::from("id"), Value::from(id));
        let updated = Value::Object(body);
        refuse_shared_instance(kind, list, Some(index), &updated)
            .and_then(|()| refuse_shared_label(list, Some(index), &updated))
            .map_err(|why| Box::new(ctx.error(400, &why)))?;
        let Some(slot) = list.get_mut(index) else {
            return Err(Box::new(Outcome::forward(String::from(
                "the server vanished",
            ))));
        };
        if button_label(slot).is_some()
            && (!same_address(slot, &updated)
                || base_path(slot) != base_path(&updated)
                || truthy(slot.get("useSsl")) != truthy(updated.get("useSsl")))
        {
            return Err(Box::new(ctx.error(
                400,
                "To replace a named server, remove it and add the new instance separately.",
            )));
        }
        *slot = updated.clone();
        if let Some(change) = old
            .zip(button_label(&updated).map(str::to_owned))
            .filter(|(old, new)| old != new && !names_a_server(doc, old))
        {
            if let Some(obj) = doc.as_object_mut() {
                obj.insert(PENDING.to_owned(), serde_json::json!(change));
            }
        }
        Ok(updated)
    })
    .await;
    let updated = match updated {
        Ok(updated) => updated,
        Err(outcome) => return outcome,
    };
    if let Err(outcome) = finish_change(ctx).await {
        return outcome;
    }
    ctx.json(&updated)
}

/// `DELETE /settings/<kind>/{id}`: the removed server. A labelled one
/// takes its open requests and statuses with it, and no user's requests go
/// there any more.
async fn delete(ctx: &Ready<'_>, kind: Kind) -> Outcome {
    if let Err(why) = admin(ctx) {
        return Outcome::forward(why);
    }
    let id = match path_number(ctx, 0) {
        Ok(id) => id,
        Err(why) => return Outcome::forward(why),
    };
    // A request being made for it is written first, so it is retired too. One
    // still being sent finds itself closed before the add and before it is
    // marked failed.
    let _server = serviceslot::write_guard(kind.media_type(), id).await;
    let _guard = super::requestcreate::REQUEST_LOCK.lock().await;
    let _labels = match label_guard(ctx).await {
        Ok(guard) => guard,
        Err(outcome) => return outcome,
    };
    // The settings write removes the routing destination and records the
    // unfinished commit together. An interrupted DELETE can be repeated by ID.
    let marker = serviceslot::retirement_key(kind.media_type(), id);
    let settings = match ctx.state.settings.current().await {
        Ok(settings) => settings,
        Err(err) => return Outcome::forward(format!("reading servers: {err:#}")),
    };
    let servers = serviceslot::servers_in(settings.data(), serviceslot::section(kind.media_type()));
    let retry = settings.data().get(&marker) == Some(&Value::Bool(true))
        && find_index(servers, id).is_none();
    let retirement = if retry || serviceslot::labelled(servers, id).is_some() {
        match serviceslot::stage_retirement(&ctx.state.db, kind.media_type(), id).await {
            Ok(tx) => Some(tx),
            Err(err) => {
                tracing::error!("Retiring {} server {id} failed: {err:#}", kind.name());
                return ctx.error(500, "Unable to retire the server. Retry deletion.");
            }
        }
    } else {
        None
    };
    let removed = mutate(ctx, |doc| {
        if retry {
            return Ok(Value::Null);
        }
        let list = server_list(doc, kind)?;
        let Some(index) = find_index(list, id) else {
            return Err(Box::new(not_found(ctx)));
        };
        let removed = list.remove(index);
        requesttargets::forget_default(doc, kind.media_type(), id);
        if let Some(old) = button_label(&removed).filter(|old| !names_a_server(doc, old)) {
            if let Some(obj) = doc.as_object_mut() {
                obj.insert(PENDING.to_owned(), serde_json::json!([old, null]));
            }
        }
        if retirement.is_some() {
            if let Some(obj) = doc.as_object_mut() {
                obj.insert(marker.clone(), Value::Bool(true));
            }
        }
        Ok(removed)
    })
    .await;
    let removed = match removed {
        Ok(removed) => removed,
        Err(outcome) => return outcome,
    };
    if let Some(tx) = retirement {
        if let Err(err) = tx.commit().await {
            tracing::error!(
                "Committing retirement of {} server {id}: {err:#}",
                kind.name()
            );
            return ctx.error(
                500,
                "Server disabled. Retry deletion by ID to finish cleanup.",
            );
        }
        if let Err(err) = ctx
            .state
            .settings
            .update(|doc| {
                if let Some(obj) = doc.as_object_mut() {
                    obj.remove(&marker);
                }
            })
            .await
        {
            tracing::warn!("Cleanup committed but retirement marker remains: {err:#}");
        }
    }
    forget_releases(ctx, kind, id).await;
    if let Err(outcome) = finish_change(ctx).await {
        return outcome;
    }
    ctx.json(&removed)
}

fn radarr_create<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(create(ctx, Kind::Radarr))
}

fn sonarr_create<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(create(ctx, Kind::Sonarr))
}

fn radarr_update<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(update(ctx, Kind::Radarr))
}

fn sonarr_update<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(update(ctx, Kind::Sonarr))
}

fn radarr_delete<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(delete(ctx, Kind::Radarr))
}

fn sonarr_delete<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(delete(ctx, Kind::Sonarr))
}

/// How one *arr call ended, in the terms axios would have reported.
enum Fetched {
    Ok(Value),
    /// axios rejected too: a network error or a non-2xx status.
    Failed(String),
}

/// Map a client result. A body that isn't JSON (an HTML page behind a
/// wrong URL base) is a string to axios, which Node's handler then trips
/// over: a failure here too.
fn classify(result: anyhow::Result<Value>) -> Fetched {
    match result {
        Ok(value) => Fetched::Ok(json_safe(value)),
        Err(e) => {
            let decode = e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_decode);
            Fetched::Failed(if decode {
                String::from("an *arr answer that isn't JSON")
            } else {
                format!("{e:#}")
            })
        }
    }
}

/// `folders.map((folder) => ({ id: folder.id, path: folder.path }))`, or
/// none where that throws.
fn root_folders(folders: &Value) -> Option<Value> {
    let items = folders.as_array()?;
    let mut out = Vec::with_capacity(items.len());
    for folder in items {
        if folder.is_null() {
            return None;
        }
        let mut entry = Map::new();
        for key in ["id", "path"] {
            if let Some(v) = folder.as_object().and_then(|m| m.get(key)) {
                entry.insert(key.to_owned(), v.clone());
            }
        }
        out.push(Value::Object(entry));
    }
    Some(Value::Array(out))
}

/// The checked body of a test call.
fn test_body(ctx: &Ready<'_>) -> Result<Value, super::Fallback> {
    admin(ctx)?;
    let body = object_body(ctx)?;
    if !fits(body, &TEST_FIELDS, &[]) {
        return Err(String::from("a body the validator may reject").into());
    }
    Ok(crate::tmdb::js_numbers(Value::Object(body.clone())))
}

/// `POST /settings/radarr/test`: profiles, root folders, tags and the URL
/// base the server reports.
fn radarr_test<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(async move {
        let server = match test_body(ctx) {
            Ok(server) => server,
            Err(why) => return Outcome::forward(why),
        };
        let timeout = api_timeout(&ctx.settings);
        let client = &ctx.state.servarr;
        let fail = |why: &str| {
            tracing::error!("Failed to test Radarr: {why}");
            ctx.error(500, "Failed to connect to Radarr")
        };
        // `.then((value) => value.urlBase).catch(() => req.body.baseUrl)`
        let url_base = match classify(client.system_status(&server, timeout).await) {
            Fetched::Ok(Value::Null) | Fetched::Failed(_) => server.get("baseUrl").cloned(),
            Fetched::Ok(Value::Object(status)) => status.get("urlBase").cloned(),
            Fetched::Ok(_) => None,
        };
        let profiles = match classify(
            client
                .get_rolling(&server, "/qualityProfile", timeout)
                .await,
        ) {
            Fetched::Failed(why) => return fail(&why),
            Fetched::Ok(v) => v,
        };
        let folders = match classify(client.get_rolling(&server, "/rootfolder", timeout).await) {
            Fetched::Failed(why) => return fail(&why),
            Fetched::Ok(v) => v,
        };
        let tags = match classify(client.tags(&server, timeout).await) {
            Fetched::Failed(why) => return fail(&why),
            Fetched::Ok(v) => v,
        };
        let Some(root_folders) = root_folders(&folders) else {
            return fail("the root folders are not a list");
        };
        let mut out = Map::new();
        out.insert(String::from("profiles"), profiles);
        out.insert(String::from("rootFolders"), root_folders);
        out.insert(String::from("tags"), tags);
        if let Some(url_base) = url_base {
            out.insert(String::from("urlBase"), url_base);
        }
        ctx.json(&Value::Object(out))
    })
}

/// `Number(systemStatus.version.split('.')[0])` compared with 3, for the
/// spellings both agree on; none for anything else.
fn major_at_most_3(version: &str) -> Option<bool> {
    let first = version.split('.').next().unwrap_or("");
    let trimmed = super::nodestate::js_trim(first);
    if trimmed.is_empty() {
        return Some(true);
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Some(trimmed.parse::<u64>().is_ok_and(|n| n <= 3));
    }
    None
}

/// Sonarr 5's metadata languages for the language slot; none on an
/// older Sonarr, or (logged) when they can't be read.
pub(super) async fn sonarr_metadata_languages(
    client: &crate::servarr::ServarrClient,
    server: &Value,
    timeout: Option<std::time::Duration>,
) -> Option<crate::sonarrmeta::MetadataLanguages> {
    let arr = crate::arr::Arr {
        client,
        server,
        timeout,
    };
    crate::sonarrmeta::metadata_languages(&arr)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(
                label = "Sonarr API",
                "Could not read Sonarr's metadata languages: {e:#}"
            );
            None
        })
}

/// `POST /settings/sonarr/test`: also language profiles for Sonarr v3,
/// and the metadata languages for Sonarr 5.
fn sonarr_test<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(async move {
        let server = match test_body(ctx) {
            Ok(server) => server,
            Err(why) => return Outcome::forward(why),
        };
        let timeout = api_timeout(&ctx.settings);
        let client = &ctx.state.servarr.for_sonarr();
        let fail = |why: &str| {
            tracing::error!("Failed to test Sonarr: {why}");
            ctx.error(500, "Failed to connect to Sonarr")
        };
        let status = match classify(client.system_status(&server, timeout).await) {
            Fetched::Failed(why) => return fail(&why),
            Fetched::Ok(v) => v,
        };
        let Some(version) = status.get("version") else {
            return fail("the system status has no version");
        };
        let Some(version) = version.as_str() else {
            return Outcome::forward(String::from("a version that isn't a string"));
        };
        let Some(v3) = major_at_most_3(version) else {
            return Outcome::forward(String::from("a version Number() may read differently"));
        };
        let url_base = status.get("urlBase").cloned();
        let profiles = match classify(
            client
                .get_rolling(&server, "/qualityProfile", timeout)
                .await,
        ) {
            Fetched::Failed(why) => return fail(&why),
            Fetched::Ok(v) => v,
        };
        let folders = match classify(client.get_rolling(&server, "/rootfolder", timeout).await) {
            Fetched::Failed(why) => return fail(&why),
            Fetched::Ok(v) => v,
        };
        let language_profiles = if v3 {
            match classify(
                client
                    .get_rolling(&server, "/languageprofile", timeout)
                    .await,
            ) {
                Fetched::Failed(why) => return fail(&why),
                Fetched::Ok(v) => v,
            }
        } else {
            Value::Null
        };
        let metadata_languages = if v3 {
            None
        } else {
            sonarr_metadata_languages(client, &server, timeout).await
        };
        let tags = match classify(client.tags(&server, timeout).await) {
            Fetched::Failed(why) => return fail(&why),
            Fetched::Ok(v) => v,
        };
        let Some(root_folders) = root_folders(&folders) else {
            return fail("the root folders are not a list");
        };
        let mut out = Map::new();
        out.insert(String::from("profiles"), profiles);
        out.insert(String::from("rootFolders"), root_folders);
        out.insert(String::from("languageProfiles"), language_profiles);
        crate::sonarrmeta::MetadataLanguages::insert_into(metadata_languages.as_ref(), &mut out);
        out.insert(String::from("tags"), tags);
        if let Some(url_base) = url_base {
            out.insert(String::from("urlBase"), url_base);
        }
        ctx.json(&Value::Object(out))
    })
}

/// `GET /settings/radarr/{id}/profiles`: each profile's id and name.
/// Failures surface axios's message in Node, so they go there.
fn radarr_profiles<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(async move {
        if let Err(why) = admin(ctx) {
            return Outcome::forward(why);
        }
        let id = match path_number(ctx, 1) {
            Ok(id) => id,
            Err(why) => return Outcome::forward(why),
        };
        let Some(list) = ctx.settings.get("/radarr").and_then(Value::as_array) else {
            return Outcome::forward(String::from("settings.radarr is not a list"));
        };
        let Some(server) = find_index(list, id).and_then(|i| list.get(i)) else {
            return not_found(ctx);
        };
        let timeout = api_timeout(&ctx.settings);
        let profiles = match classify(
            ctx.state
                .servarr
                .get_rolling(server, "/qualityProfile", timeout)
                .await,
        ) {
            Fetched::Ok(v) => v,
            Fetched::Failed(why) => {
                return Outcome::forward(format!("fetching profiles failed: {why}"));
            }
        };
        let Some(items) = profiles.as_array() else {
            return Outcome::forward(String::from("profiles that aren't a list"));
        };
        let mut out = Vec::with_capacity(items.len());
        for profile in items {
            if profile.is_null() {
                return Outcome::forward(String::from("a null profile"));
            }
            out.push(Value::Object(super::nodestate::pick(
                profile,
                &["id", "name"],
            )));
        }
        ctx.json(&Value::Array(out))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::ops::ControlFlow;

    #[test]
    fn helpers() {
        let mut list = vec![
            json!({"id": 0, "is4k": false, "isDefault": true}),
            json!({"id": 1, "is4k": true, "isDefault": true}),
        ];
        let body = json!({"isDefault": true, "is4k": false});
        if let Some(body) = body.as_object() {
            clear_defaults(&mut list, body);
        }
        assert_eq!(
            list.first(),
            Some(&json!({"id": 0, "is4k": false, "isDefault": false})),
            "cleared"
        );
        assert_eq!(
            list.get(1),
            Some(&json!({"id": 1, "is4k": true, "isDefault": true})),
            "kept"
        );
        assert_eq!(find_index(&list, 1), Some(1), "found");
        assert_eq!(find_index(&list, 7), None, "missing");
        assert_eq!(major_at_most_3("3.0.10"), Some(true), "v3");
        assert_eq!(major_at_most_3("4.0.0"), Some(false), "v4");
        assert_eq!(major_at_most_3("v4"), None, "unclear");
        assert_eq!(
            root_folders(&json!([{"id": 1, "path": "/m", "freeSpace": 2}, 5])),
            Some(json!([{"id": 1, "path": "/m"}, {}])),
            "folders"
        );
        assert_eq!(root_folders(&json!([null])), None, "null folder throws");
    }

    /// A body the routes take; `extra` replaces or adds keys.
    fn server(extra: &Value) -> Value {
        let mut server = json!({
            "name": "Main", "hostname": "arr.test", "port": 7878, "apiKey": "main-key", "useSsl": false,
            "activeProfileId": 1, "activeProfileName": "HD", "activeDirectory": "/m", "is4k": false,
            "minimumAvailability": "released", "enableSeasonFolders": true, "isDefault": true, "syncEnabled": true
        });
        crate::settings::merge(&mut server, extra.clone());
        server
    }

    /// [`server`] as another instance with a label.
    fn dub(extra: &Value) -> Value {
        let mut server = server(
            &json!({"name": "Dub server", "port": 7879, "apiKey": "dub-key", "isDefault": false, "buttonLabel": "Dub"}),
        );
        crate::settings::merge(&mut server, extra.clone());
        server
    }

    fn settled(body: &Value, stored: Option<&Value>) -> Result<Value, &'static str> {
        let mut body = body.as_object().cloned().unwrap_or_default();
        settle_label(&mut body, stored).map(|()| Value::Object(body))
    }

    #[test]
    fn a_label_is_checked_when_it_is_set() {
        let plain = server(&json!({}));
        assert_eq!(settled(&plain, None), Ok(plain.clone()), "as before");
        assert_eq!(
            settled(&plain, Some(&plain)),
            Ok(plain.clone()),
            "an ordinary update too"
        );
        for blank in [json!(""), json!("  "), Value::Null] {
            let body = server(&json!({"buttonLabel": blank}));
            assert_eq!(settled(&body, None), Ok(plain.clone()), "none: {blank}");
            assert_eq!(settled(&body, Some(&plain)), Ok(plain.clone()), "{blank}");
        }
        let saved = settled(&dub(&json!({"buttonLabel": "  Dub "})), None);
        assert_eq!(saved, Ok(dub(&json!({}))), "trimmed");
        for (extra, says) in [
            (json!({"isDefault": true}), "default"),
            (json!({"is4k": true}), "4K"),
            (json!({"syncEnabled": false}), "Enable Scan"),
            (json!({"syncEnabled": null}), "Enable Scan"),
        ] {
            let stored = dub(&json!({}));
            for stored in [None, Some(&stored)] {
                let refused = settled(&dub(&extra), stored);
                assert!(
                    refused.as_ref().is_err_and(|why| why.contains(says)),
                    "{extra}: {refused:?}"
                );
            }
        }
    }

    #[test]
    fn a_label_is_fixed_when_the_server_is_added() {
        let (plain, labelled) = (server(&json!({})), dub(&json!({})));
        let renamed = dub(&json!({"buttonLabel": "Original audio"}));
        assert_eq!(settled(&renamed, Some(&labelled)), Ok(renamed), "renamed");
        let mut silent = labelled.clone();
        if let Some(map) = silent.as_object_mut() {
            map.shift_remove("buttonLabel");
        }
        assert_eq!(
            settled(&silent, Some(&labelled)).map(|s| s.get("buttonLabel").cloned()),
            Ok(Some(json!("Dub"))),
            "an update that doesn't mention it keeps it"
        );
        assert!(
            settled(&server(&json!({"isDefault": true})), Some(&labelled)).is_err(),
            "and is still held to its rules"
        );
        for blank in [json!(""), json!(" "), Value::Null] {
            let body = dub(&json!({"buttonLabel": blank}));
            assert!(settled(&body, Some(&labelled)).is_err(), "removed: {blank}");
        }
        assert!(settled(&labelled, Some(&plain)).is_err(), "added later");
    }

    #[test]
    fn two_entries_for_one_instance() {
        let base = dub(&json!({"baseUrl": "/radarr"}));
        let same = |extra: Value| same_instance(&base, &dub(&extra));
        for spelling in ["/radarr", "/radarr/", "radarr", "/Radarr"] {
            assert!(
                same(json!({"baseUrl": spelling, "apiKey": "x"})),
                "{spelling}"
            );
        }
        assert!(
            same(json!({"baseUrl": "/radarr", "hostname": "ARR.test", "apiKey": "x"})),
            "the host's case doesn't matter"
        );
        assert!(
            same(json!({"hostname": "10.0.0.1", "port": 443})),
            "one API key under two addresses"
        );
        assert!(!same(json!({"apiKey": "x"})), "another base URL");
        assert!(
            !same(json!({"baseUrl": "/radarr", "port": 1, "apiKey": "x"})),
            "another port"
        );
        let root = |base_url: Value| dub(&json!({"baseUrl": base_url, "apiKey": "a"}));
        let absent = dub(&json!({"apiKey": "b"}));
        for spelling in [json!(""), json!("/"), Value::Null] {
            assert!(same_instance(&root(spelling), &absent), "no base URL");
        }
        let keyless = |port: i64| dub(&json!({"port": port, "apiKey": ""}));
        assert!(!same_instance(&keyless(1), &keyless(2)), "no key to share");
    }

    use crate::dbtx::scratch::{self, ints};
    use crate::routes::testkit::Kit;

    /// `native` by the admin: the status and the answer.
    async fn call(
        kit: &Kit,
        native: crate::routes::Native,
        (method, uri): (Method, &str),
        body: Option<Value>,
    ) -> anyhow::Result<(u16, Value)> {
        kit.call(native, (method, uri), Some((1, 2)), body).await
    }

    async fn add(kit: &Kit, body: Value) -> anyhow::Result<(u16, Value)> {
        call(
            kit,
            radarr_create,
            (Method::POST, "/api/v1/settings/radarr"),
            Some(body),
        )
        .await
    }

    async fn put(kit: &Kit, id: i64, body: Value) -> anyhow::Result<(u16, Value)> {
        let uri = format!("/api/v1/settings/radarr/{id}");
        call(kit, radarr_update, (Method::PUT, &uri), Some(body)).await
    }

    async fn drop_server(kit: &Kit, id: i64) -> anyhow::Result<u16> {
        let uri = format!("/api/v1/settings/radarr/{id}");
        Ok(call(kit, radarr_delete, (Method::DELETE, &uri), None)
            .await?
            .0)
    }

    fn id_of((status, server): &(u16, Value)) -> (u16, Option<i64>) {
        (*status, server.get("id").and_then(Value::as_i64))
    }

    #[tokio::test]
    async fn ordinary_servers_are_numbered_and_saved_as_before() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("arrsettings-plain").await?;
        // Titles remember servers that are long gone; that never mattered.
        scratch::run(
            &scratch.db,
            &[
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "serviceId") VALUES (1, 'movie', 603, 8)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "serverId") VALUES (1, 1, 'movie', 1, 1)"#,
            ],
        )
        .await?;
        let kit = Kit::new("arrsettings-plain", scratch.db.clone(), json!({}))?;
        let first = add(&kit, server(&json!({}))).await?;
        let mut expected = server(&json!({}));
        crate::settings::merge(&mut expected, json!({"id": 0}));
        assert_eq!(first, (201, expected), "the body and its id");
        // The same instance twice is allowed without a label.
        assert_eq!(id_of(&add(&kit, server(&json!({}))).await?), (201, Some(1)));
        assert_eq!(drop_server(&kit, 1).await?, 200, "deleted");
        assert_eq!(
            id_of(&add(&kit, server(&json!({}))).await?),
            (201, Some(1)),
            "the last id is used again"
        );
        assert_eq!(put(&kit, 1, server(&json!({}))).await?.0, 200, "updated");
        assert_eq!(drop_server(&kit, 1).await?, 200, "deleted");
        let requests = r#"SELECT "status" FROM "media_request""#;
        assert_eq!(ints(&scratch.db, requests).await?, [1], "its request stays");
        let settings = kit.state.settings.current().await?;
        assert_eq!(settings.get("/lastLabelledServerIds"), None, "no trace");
        Ok(())
    }

    #[tokio::test]
    async fn version_names_tell_the_servers_apart() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("arrsettings-names").await?;
        let kit = Kit::new("arrsettings-names", scratch.db.clone(), json!({}))?;
        let other = |label: &str| {
            dub(&json!({"name": "Other", "port": 7880, "apiKey": "o", "buttonLabel": label}))
        };
        assert_eq!(id_of(&add(&kit, server(&json!({}))).await?), (201, Some(0)));
        assert_eq!(
            id_of(&add(&kit, dub(&json!({}))).await?),
            (201, Some(1)),
            "the first of its name"
        );
        // However it is written, it reads the same in the UI.
        for (name, says) in [
            ("Dub", "Dub server"),
            (" dUB ", "Dub server"),
            ("Standard", "normal version"),
            ("standard", "normal version"),
        ] {
            let (status, answer) = add(&kit, other(name)).await?;
            let why = answer.get("message").and_then(Value::as_str);
            assert_eq!(status, 400, "{name}: {answer}");
            assert!(why.is_some_and(|w| w.contains(says)), "{name}: {why:?}");
        }
        assert_eq!(
            id_of(&add(&kit, other("Kids")).await?),
            (201, Some(2)),
            "another name"
        );
        for name in ["Dub", "STANDARD"] {
            assert_eq!(put(&kit, 2, other(name)).await?.0, 400, "renamed: {name}");
        }
        assert_eq!(put(&kit, 2, other("kids")).await?.0, 200, "its own name");
        // A Sonarr is not in a Radarr's way: they never appear together.
        let sonarr = (Method::POST, "/api/v1/settings/sonarr");
        let (status, answer) = call(&kit, sonarr_create, sonarr, Some(other("Dub"))).await?;
        assert_eq!(status, 201, "{answer}");
        // A normal server has no version name to clash with.
        let plain =
            server(&json!({"name": "Dub", "port": 7990, "apiKey": "p", "isDefault": false}));
        assert_eq!(add(&kit, plain).await?.0, 201, "a plain name");
        Ok(())
    }

    #[tokio::test]
    async fn a_labelled_servers_id_is_never_used_twice() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("arrsettings-ids").await?;
        let db = &scratch.db;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "serviceId") VALUES (1, 'movie', 603, 3), (2, 'tv', 1399, 50)"#,
            ],
        )
        .await?;
        let kit = Kit::new("arrsettings-ids", db.clone(), json!({}))?;
        assert_eq!(id_of(&add(&kit, server(&json!({}))).await?), (201, Some(0)));
        assert_eq!(
            id_of(&add(&kit, dub(&json!({}))).await?),
            (201, Some(4)),
            "past the id a movie still names, not a series"
        );
        scratch::run(
            db,
            &[
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "isServiceRequest", "serverId") VALUES
                    (1, 1, 'movie', 1, true, 4), (2, 4, 'movie', 1, true, 4), (3, 5, 'movie', 1, true, 4), (4, 1, 'movie', 1, false, 0)"#,
                r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status") VALUES (1, 4, 5)"#,
            ],
        )
        .await?;
        db.execute(r#"CREATE TRIGGER retirement_failure BEFORE DELETE ON "media_service_status" BEGIN SELECT RAISE(ABORT,'busy'); END"#,&[]).await?;
        assert_eq!(drop_server(&kit, 4).await?, 500);
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media_request" ORDER BY "id""#).await?,
            [1, 4, 5, 1]
        );
        db.execute("DROP TRIGGER retirement_failure", &[]).await?;
        let blocked = kit.state.env.config_dir.join("settings.json.tmp");
        std::fs::create_dir(&blocked)?;
        assert_eq!(drop_server(&kit, 4).await?, 500, "settings write fails");
        std::fs::remove_dir(&blocked)?;
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media_request" ORDER BY "id""#).await?,
            [1, 4, 5, 1]
        );
        assert_eq!(
            ints(db, r#"SELECT "serviceId" FROM "media_service_status""#).await?,
            [4]
        );
        assert_eq!(drop_server(&kit, 4).await?, 200, "deleted");
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media_request" ORDER BY "id""#).await?,
            [3, 3, 5, 1],
            "its open requests are declined"
        );
        let statuses = r#"SELECT "id" FROM "media_service_status""#;
        assert!(
            ints(db, statuses).await?.is_empty(),
            "its statuses are gone"
        );
        // Even with nothing left in the database that names it.
        scratch::run(db, &[r#"DELETE FROM "media_request""#]).await?;
        assert_eq!(
            id_of(&add(&kit, server(&json!({"isDefault": false}))).await?),
            (201, Some(5)),
            "an ordinary server doesn't get it"
        );
        assert_eq!(
            id_of(&add(&kit, dub(&json!({}))).await?),
            (201, Some(6)),
            "nor does the next labelled one"
        );
        Ok(())
    }

    #[tokio::test]
    async fn retry_after_settings_were_saved_finishes_retirement() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("arrsettings-resume").await?;
        let db = &scratch.db;
        scratch::run(db,&[
            r#"INSERT INTO "media" ("id","mediaType","tmdbId") VALUES (1,'movie',603)"#,
            r#"INSERT INTO "media_request" ("id","status","type","mediaId","isServiceRequest","serverId") VALUES (1,2,'movie',1,true,4)"#,
        ]).await?;
        let kit = Kit::new("arrsettings-resume", db.clone(), json!({}))?;
        let key = serviceslot::retirement_key("movie", 4);
        kit.state
            .settings
            .update(|doc| {
                if let Some(obj) = doc.as_object_mut() {
                    obj.insert(key.clone(), Value::Bool(true));
                }
            })
            .await?;
        assert_eq!(drop_server(&kit, 4).await?, 200);
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media_request""#).await?,
            [3]
        );
        assert!(kit
            .state
            .settings
            .current()
            .await?
            .data()
            .get(&key)
            .is_none());
        assert_eq!(drop_server(&kit, 4).await?, 404);
        Ok(())
    }

    #[tokio::test]
    async fn a_proxy_path_cannot_be_replaced_by_changing_case() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("arrsettings-case").await?;
        let kit = Kit::new("arrsettings-case", scratch.db.clone(), json!({}))?;
        let (status, Some(id)) = id_of(&add(&kit, dub(&json!({"baseUrl":"/Dub"}))).await?) else {
            anyhow::bail!("no id")
        };
        assert_eq!(status, 201);
        assert_eq!(put(&kit, id, dub(&json!({"baseUrl":"/dub"}))).await?.0, 400);
        Ok(())
    }

    #[tokio::test]
    async fn a_labelled_server_needs_its_own_instance() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("arrsettings-twin").await?;
        let kit = Kit::new("arrsettings-twin", scratch.db.clone(), json!({}))?;
        assert_eq!(add(&kit, server(&json!({}))).await?.0, 201, "the default");
        let twin = json!({"port": 7878, "baseUrl": "/", "hostname": "Arr.Test"});
        let (status, answer) = add(&kit, dub(&twin)).await?;
        assert_eq!(status, 400, "the default server's address");
        assert!(
            answer
                .get("message")
                .and_then(Value::as_str)
                .is_some_and(|m| m.contains("\"Main\"")),
            "names the entry: {answer}"
        );
        let same_key = json!({"apiKey": "main-key"});
        assert_eq!(add(&kit, dub(&same_key)).await?.0, 400, "its API key");
        assert_eq!(
            id_of(&add(&kit, dub(&json!({}))).await?),
            (201, Some(1)),
            "another instance; the refused ones took no id"
        );

        // The other direction: an ordinary entry pointed at the dub.
        let at_dub = json!({"port": 7879});
        assert_eq!(put(&kit, 0, server(&at_dub)).await?.0, 400, "moved there");
        assert_eq!(add(&kit, server(&at_dub)).await?.0, 400, "added there");
        assert_eq!(put(&kit, 1, dub(&twin)).await?.0, 400, "the dub moved");
        assert_eq!(put(&kit, 0, server(&json!({}))).await?.0, 200, "as it was");

        let replacement = dub(&json!({"hostname":"other.test","apiKey":"unrelated"}));
        assert_eq!(
            put(&kit, 1, replacement).await?.0,
            400,
            "a different instance needs a fresh slot"
        );
        let renamed = put(&kit, 1, dub(&json!({"buttonLabel": "Italian"}))).await?;
        assert_eq!(renamed.0, 200, "renamed");
        let removed = put(&kit, 1, dub(&json!({"buttonLabel": ""}))).await?;
        assert_eq!(removed.0, 400, "not removed");
        let added = put(&kit, 0, server(&json!({"buttonLabel": "Main"}))).await?;
        assert_eq!(added.0, 400, "not given to an existing server");
        let settings = kit.state.settings.current().await?;
        let label = |i: usize| settings.get(&format!("/radarr/{i}/buttonLabel")).cloned();
        assert_eq!(
            (label(0), label(1)),
            (None, Some(json!("Italian"))),
            "refusals changed nothing"
        );
        assert_eq!(
            settings.get("/radarr/0/port"),
            Some(&json!(7878)),
            "nor moved the default"
        );
        Ok(())
    }

    /// Sonarr's list is numbered and retired on its own.
    #[tokio::test]
    async fn a_deleted_sonarr_leaves_radarrs_requests_alone() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("arrsettings-sonarr").await?;
        let db = &scratch.db;
        scratch::run(db, &scratch::PENDING_SEASON_ONE).await?;
        let kit = Kit::new("arrsettings-sonarr", db.clone(), json!({}))?;
        assert_eq!(id_of(&add(&kit, dub(&json!({}))).await?), (201, Some(0)));
        let uri = "/api/v1/settings/sonarr";
        let created = call(
            &kit,
            sonarr_create,
            (Method::POST, uri),
            Some(dub(&json!({}))),
        )
        .await?;
        assert_eq!(id_of(&created), (201, Some(0)), "the same id as Radarr's");
        scratch::run(
            db,
            &[
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId") VALUES (2, 'movie', 603)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "isServiceRequest", "serverId") VALUES (2, 1, 'tv', 1, true, 0), (3, 1, 'movie', 2, true, 0)"#,
                r#"INSERT INTO "season_request" ("seasonNumber", "status", "requestId") VALUES (1, 1, 2)"#,
            ],
        )
        .await?;
        let uri = "/api/v1/settings/sonarr/0";
        let deleted = call(&kit, sonarr_delete, (Method::DELETE, uri), None).await?;
        assert_eq!(deleted.0, 200, "deleted");
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media_request" ORDER BY "id""#).await?,
            [1, 3, 1],
            "only the series request of that server"
        );
        assert_eq!(
            ints(
                db,
                r#"SELECT "status" FROM "season_request" ORDER BY "requestId""#
            )
            .await?,
            [1, 3],
            "with its season"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_deleted_server_leaves_everyones_targets() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("arrsettings-targets").await?;
        let db = &scratch.db;
        let kit = Kit::new("arrsettings-targets", db.clone(), json!({}))?;
        assert_eq!(add(&kit, server(&json!({}))).await?.0, 201, "the default");
        for (name, id) in [("dub", 1), ("kids", 2)] {
            let own = json!({"hostname": name, "apiKey": name, "buttonLabel": name});
            assert_eq!(id_of(&add(&kit, dub(&own)).await?), (201, Some(id)));
        }
        let default = json!({"main": {"defaultRequestTargets": {"movie": [1], "tv": [1]}}});
        kit.state
            .settings
            .update(|doc| crate::settings::merge(doc, default))
            .await?;
        scratch::run(
            db,
            &[r#"INSERT INTO "user" ("id", "email", "avatar", "requestTargets") VALUES
                (1, 'a', '', '{"movie":["standard",1],"tv":[1]}'), (2, 'b', '', '{"movie":[1],"tv":null}'),
                (3, 'c', '', '{"movie":[2],"tv":null}'), (4, 'd', '', NULL)"#],
        )
        .await?;
        assert_eq!(drop_server(&kit, 1).await?, 200, "deleted");
        let users = r#"SELECT "requestTargets" AS "t" FROM "user" ORDER BY "id""#;
        let stored: Vec<Value> = db
            .rows(users, &[])
            .await?
            .iter()
            .map(|r| r.get("t").cloned().unwrap_or_default())
            .collect();
        assert_eq!(
            stored,
            [
                // Series targets name Sonarr servers: another 1.
                json!(r#"{"movie":["standard"],"tv":[1]}"#),
                Value::Null,
                json!(r#"{"movie":[2],"tv":null}"#),
                Value::Null
            ],
            "whoever is left without one follows the default"
        );
        let settings = kit.state.settings.current().await?;
        assert_eq!(
            settings.get("/main/defaultRequestTargets"),
            Some(&json!({"movie": ["standard"], "tv": [1]})),
            "which is standard again"
        );
        assert_eq!(
            requesttargets::effective(&settings, None, "movie"),
            [serviceslot::Slot::Standard],
            "for everybody"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_renamed_version_still_plays_first() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("arrsettings-rename").await?;
        let db = &scratch.db;
        let kit = Kit::new("arrsettings-rename", db.clone(), json!({}))?;
        assert_eq!(add(&kit, server(&json!({}))).await?.0, 201, "the default");
        let named =
            |label: &str| dub(&json!({"hostname": "dub", "apiKey": "dub", "buttonLabel": label}));
        assert_eq!(id_of(&add(&kit, named("Dub")).await?), (201, Some(1)));
        let sonarr = json!({"sonarr": [{"id": 7, "buttonLabel": "dub"}]});
        kit.state
            .settings
            .update(|doc| crate::settings::merge(doc, sonarr))
            .await?;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar") VALUES (1, 'a', ''), (2, 'b', ''), (3, 'c', '')"#,
                r#"INSERT INTO "user_settings" ("userId", "playVersion") VALUES (1, 'DUB'), (2, 'standard'), (3, NULL)"#,
            ],
        )
        .await?;
        let stored = || async {
            let rows = r#"SELECT "playVersion" AS "v" FROM "user_settings" ORDER BY "userId""#;
            let rows = db.rows(rows, &[]).await?;
            anyhow::Ok(
                rows.iter()
                    .map(|r| r.get("v").cloned().unwrap_or_default())
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(put(&kit, 1, named("Türkçe")).await?.0, 200, "renamed");
        assert_eq!(
            stored().await?,
            [json!("DUB"), json!("standard"), Value::Null],
            "Sonarr still has it"
        );
        let none = json!({"sonarr": Value::Null});
        kit.state
            .settings
            .update(|doc| crate::settings::merge(doc, none))
            .await?;
        assert_eq!(put(&kit, 1, named("Dub")).await?.0, 200, "back");
        assert_eq!(put(&kit, 1, named("Turkish")).await?.0, 200, "renamed");
        assert_eq!(
            stored().await?,
            [json!("Turkish"), json!("standard"), Value::Null],
            "whoever played it first still does"
        );
        kit.state
            .settings
            .update(|doc| {
                if let Some(obj) = doc.as_object_mut() {
                    obj.insert(PENDING.to_owned(), json!(["Dub", "Turkish"]));
                }
            })
            .await?;
        db.execute(
            r#"UPDATE "user_settings" SET "playVersion" = 'Dub' WHERE "userId" = 1"#,
            &[],
        )
        .await?;
        finish_label_change(&kit.state).await?;
        assert_eq!(
            stored().await?,
            [json!("Turkish"), json!("standard"), Value::Null]
        );
        assert_eq!(drop_server(&kit, 1).await?, 200);
        assert_eq!(
            stored().await?,
            [Value::Null, json!("standard"), Value::Null]
        );
        Ok(())
    }

    /// Deleting a server clears its releases, and so does adding one: a
    /// server deleted earlier may have left some under the same id.
    #[tokio::test]
    async fn servers_dont_inherit_releases() -> anyhow::Result<()> {
        use crate::dbtx::scratch;

        const SEED: [&str; 3] = [
            r#"INSERT INTO "release_sync_state" ("source", "sourceServerId", "lastSuccessfulBackfillAt") VALUES ('radarr', 0, CURRENT_TIMESTAMP)"#,
            r#"INSERT INTO "release_occurrence" ("source", "sourceServerId", "sourceItemId", "mediaType", "title", "dateType", "startsAt", "firstSeenAt", "lastSeenAt") VALUES ('radarr', 0, 7, 'movie', 'Movie', 'digital', '2026-09-01 00:00:00.000', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"#,
            r#"INSERT INTO "release_occurrence" ("source", "sourceServerId", "sourceItemId", "mediaType", "title", "dateType", "startsAt", "firstSeenAt", "lastSeenAt") VALUES ('sonarr', 0, 7, 'tv', 'Show', 'air', '2026-09-01 00:00:00.000', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"#,
        ];
        const LEFT: &str = r#"SELECT (SELECT COUNT(*) FROM "release_occurrence" WHERE "source" = 'radarr') + (SELECT COUNT(*) FROM "release_sync_state")"#;
        let scratch = scratch::sqlite("arr-releases").await?;
        let db = &scratch.db;
        scratch::run(db, &SEED).await?;
        let kit = Kit::new("arr-releases", db.clone(), json!({}))?;
        let server = json!({
            "name": "Radarr", "hostname": "127.0.0.1", "port": 7878, "apiKey": "k", "useSsl": false,
            "activeProfileId": 1, "activeProfileName": "Any", "activeDirectory": "/movies",
            "is4k": false, "minimumAvailability": "released", "isDefault": true
        });
        let uri = "/api/v1/settings/radarr";
        let (parts, ()) = axum::http::Request::post(uri)
            .header("content-type", "application/json")
            .header("content-length", "2")
            .body(())?
            .into_parts();
        let create = Ready {
            state: &kit.state,
            shared: std::sync::Arc::clone(&kit.state),
            settings: std::sync::Arc::clone(&kit.settings),
            user: Some(crate::auth::CurrentUser {
                id: 1,
                permissions: 2,
                webpush_enabled: false,
                locale: None,
                show_adult: false,
            }),
            req: &parts,
            body: Some(server),
        };
        let Outcome::Done(created) = radarr_create(&create).await else {
            anyhow::bail!("the create was refused");
        };
        assert_eq!(created.status().as_u16(), 201, "created");
        assert_eq!(
            kit.state.settings.current().await?.get("/radarr/0/id"),
            Some(&json!(0)),
            "the id is reused"
        );
        assert_eq!(ints(db, LEFT).await?, [0], "cleared for the new one");
        scratch::run(db, SEED.get(..2).unwrap_or_default()).await?;
        let (status, _) = kit
            .call(
                radarr_delete,
                (Method::DELETE, &format!("{uri}/0")),
                Some((1, 2)),
                None,
            )
            .await?;
        assert_eq!(status, 200, "deleted");
        assert_eq!(ints(db, LEFT).await?, [0], "cleared with it");
        assert_eq!(
            ints(db, r#"SELECT COUNT(*) FROM "release_occurrence""#).await?,
            [1],
            "the Sonarr server with that id keeps its own"
        );
        Ok(())
    }

    /// Concurrent adds each take the next id from the latest list and all
    /// of them stay (they used to share one id, and only one was kept).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_adds_keep_every_server() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-arrsettings-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        let store = std::sync::Arc::new(crate::settings::SettingsStore::new(&dir));
        let mut adds = tokio::task::JoinSet::new();
        for n in 0..20 {
            let store = std::sync::Arc::clone(&store);
            let body = json!({"name": format!("radarr {n}"), "isDefault": false});
            let body = body.as_object().cloned().unwrap_or_default();
            adds.spawn(async move {
                let added = store
                    .mutate(|doc| {
                        append_server(doc, Kind::Radarr, body, -1)
                            .map_or(ControlFlow::Break(()), ControlFlow::Continue)
                    })
                    .await
                    .ok()?;
                added.continue_value()?.get("id").and_then(Value::as_i64)
            });
        }
        let mut ids = Vec::new();
        while let Some(id) = adds.join_next().await {
            ids.extend(id?);
        }
        ids.sort_unstable();
        assert_eq!(ids, (0..20).collect::<Vec<_>>(), "distinct ids");
        let file: Value = serde_json::from_slice(&std::fs::read(dir.join("settings.json"))?)?;
        let mut saved: Vec<i64> = file
            .get("radarr")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|server| server.get("id").and_then(Value::as_i64))
            .collect();
        saved.sort_unstable();
        assert_eq!(saved, ids, "every server saved");
        std::fs::remove_dir_all(&dir).ok();
        Ok(())
    }
}
