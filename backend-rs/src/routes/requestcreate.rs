//! `POST /request`: `MediaRequest.request()` for movies, seasons and
//! episode selections.
//!
//! Permission, quota, blocklist and duplicate checks, override rules and
//! Sonarr defaults, then the media row and the request are written and the
//! insert hooks run (`crate::lifecycle`). Episode selections resolve the
//! TVDB episode catalog (`super::episodeselect`); replacing an ongoing
//! episode request stays with Node.
//!
//! A body that names no server makes one request for each copy the user's
//! requests go to (`crate::requesttargets`) and that still lacks the title:
//! all of them, or none.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::http::Method;
use serde_json::{Map, Value};

use super::draft::{
    body_object, current_user, fail_on_err, forward_on_err, inserted_media_json, media_type,
    opt_text, user_json, Column, Draft, RETURNING_ID,
};
use super::episodeselect::{self, Refused, Resolved, Selection};
use super::listwrite::{insert_media_in, main_locale, media_row};
use super::overriderule::{self, RuleInput};
use super::related::Related;
use super::{Outcome, Ready, Table};
use crate::auth::CurrentUser;
use crate::db::{Bind, MediaRow, OverrideRuleRow, QuotaWindow, RequestRow};
use crate::dbtx::Exec;
use crate::jobs::episode_request_sync::{recorded_start, CatalogEpisode, Progress};
use crate::jobs::syncutil::Tx;
use crate::lifecycle::{Entity, Lc, UserRel, APPROVED, COMPLETED, DECLINED, PENDING};
use crate::requesttargets;
use crate::serviceslot::{self, Slot};
use crate::settings::public::truthy;

type Native<'a> = Pin<Box<dyn Future<Output = Outcome> + Send + 'a>>;

/// `Permission` bits.
const ADMIN: i64 = 2;
const MANAGE_USERS: i64 = 8;
const MANAGE_REQUESTS: i64 = 16;
const REQUEST: i64 = 32;
const AUTO_APPROVE: i64 = 128;
const AUTO_APPROVE_MOVIE: i64 = 256;
const AUTO_APPROVE_TV: i64 = 512;
const REQUEST_4K: i64 = 1024;
const REQUEST_4K_MOVIE: i64 = 2048;
const REQUEST_4K_TV: i64 = 4096;
const REQUEST_ADVANCED: i64 = 8192;
const AUTO_APPROVE_4K: i64 = 32_768;
const AUTO_APPROVE_4K_MOVIE: i64 = 65_536;
const AUTO_APPROVE_4K_TV: i64 = 131_072;
const REQUEST_MOVIE: i64 = 262_144;
const REQUEST_TV: i64 = 524_288;

/// `MediaStatus`.
const M_UNKNOWN: i64 = 1;
const M_PENDING: i64 = 2;
const M_PROCESSING: i64 = 3;
const M_PARTIALLY_AVAILABLE: i64 = 4;
const M_AVAILABLE: i64 = 5;
const M_BLOCKLISTED: i64 = 6;
const M_DELETED: i64 = 7;

/// `requestLock` and `mediaLock`: one request created or edited at a time.
///
/// Held from reading the quotas and the title's requests to the commit, so
/// two of them can't both claim the same title, season or quota. Never held
/// while another server is asked: that would make everyone wait for it.
pub static REQUEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// This module's routes.
pub(super) const ROUTES: &Table = &[("/api/v1/request", Method::POST, create)];

/// `MediaRequest`'s columns in declaration order.
pub(super) const REQUEST_COLUMNS: [Column; 22] = [
    ("id", false, true),
    ("status", false, false),
    ("createdAt", false, true),
    ("updatedAt", false, true),
    ("type", false, false),
    ("episodeSelectionType", true, false),
    ("episodeStartTvdbId", true, false),
    ("episodeEndTvdbId", true, false),
    ("watchAheadCount", true, false),
    ("watchAheadInactiveAt", true, false),
    ("ongoingEpisodeRequestKey", true, false),
    ("tvQuotaUnits", false, true),
    ("is4k", false, true),
    // Not read back: only a service request prints it. `requestGroup` isn't
    // listed, as only a request that has one prints it.
    ("isServiceRequest", false, false),
    ("serverId", true, false),
    ("profileId", true, false),
    ("rootFolder", true, false),
    ("languageProfileId", true, false),
    ("metadataLanguageId", true, false),
    ("tags", true, false),
    ("isAutoRequest", false, true),
    ("ignoreQuota", false, true),
];

/// `hasPermission(bits, value, { type: 'or' })`.
pub(super) const fn has_any(permissions: i64, bits: i64) -> bool {
    bits == 0 || permissions & ADMIN != 0 || permissions & bits != 0
}

/// `hasPermission([...], value)`: every bit.
pub(super) const fn has_all(permissions: i64, bits: i64) -> bool {
    permissions & ADMIN != 0 || permissions & bits == bits
}

/// `seasons`: a list or `all`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seasons {
    All,
    List(Vec<i64>),
}

/// The body as the spec lets it through, minus episode selections.
#[derive(Debug, Clone)]
struct Body {
    media_type: &'static str,
    media_id: i64,
    tvdb_id: Option<i64>,
    seasons: Option<Seasons>,
    /// `is4k ?? false`.
    is4k: bool,
    /// `isServiceRequest`: for the copy on the labelled server `server_id`.
    /// `is4k` is then false.
    service: bool,
    /// Only from those who may pick a server, like `service`.
    server_id: Option<i64>,
    profile_id: Option<i64>,
    root_folder: Option<String>,
    language_profile_id: Option<i64>,
    /// `metadataLanguageId`: an explicit Sonarr 5 metadata language.
    metadata_language_id: Option<i64>,
    user_id: Option<i64>,
    ignore_quota: Option<bool>,
    tags: Option<Vec<i64>>,
    /// `options.isAutoRequest` (the Plex watchlist sync).
    is_auto_request: bool,
    /// `episodeSelection`, when sent.
    episode_selection: Option<Value>,
}

impl Body {
    /// The copy of the title the body asks for.
    fn slot(&self) -> Slot {
        if self.service {
            Slot::Service(self.server_id.unwrap_or(serviceslot::NO_SERVER))
        } else {
            Slot::quality(self.is4k)
        }
    }

    /// This request for one of the user's targets. The options picked with
    /// it are the default server's: other servers number theirs their own way.
    fn aimed_at(&self, slot: Slot) -> Self {
        let mut body = self.clone();
        if let Slot::Service(id) = slot {
            body.service = true;
            body.server_id = Some(id);
            body.profile_id = None;
            body.root_folder = None;
            body.language_profile_id = None;
            body.metadata_language_id = None;
            body.tags = None;
        }
        body
    }

    /// The settings section of the servers that can take the request.
    fn section(&self) -> &'static str {
        serviceslot::section(self.media_type)
    }
}

fn int_list(value: &Value, what: &str) -> Result<Vec<i64>, String> {
    value
        .as_array()
        .ok_or_else(|| format!("{what} isn't a list"))?
        .iter()
        .map(|v| {
            v.as_i64()
                .ok_or_else(|| format!("{what} has a non-integer"))
        })
        .collect()
}

/// The body as `createRequest` reads it; keys it doesn't read (even
/// `__proto__`, which `JSON.parse` makes an own property) change nothing.
/// Neither do the ones that name a server without the permission
/// (`advanced`): an admin decides where those requests go.
fn parse_body(body: &Map<String, Value>, advanced: bool) -> Result<Body, super::Fallback> {
    use super::params::body_int;
    let seasons = match body.get("seasons") {
        None => None,
        Some(Value::String(s)) if s == "all" => Some(Seasons::All),
        Some(v) => {
            let list = int_list(v, "seasons")?;
            if list.iter().any(|n| *n < 0) {
                return Err(String::from("a negative season; the validator answers").into());
            }
            Some(Seasons::List(list))
        }
    };
    let user_id = match body.get("userId") {
        None | Some(Value::Null) => None,
        Some(_) => body_int(body, "userId")?,
    };
    let ignore_quota = match body.get("ignoreQuota") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(String::from("ignoreQuota isn't a boolean").into()),
    };
    let is4k = match body.get("is4k") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(String::from("is4k isn't a boolean; the validator's to check").into())
        }
    };
    let service = match body.get("isServiceRequest") {
        None => false,
        Some(Value::Bool(b)) => *b && advanced,
        Some(_) => return Err(String::from("isServiceRequest isn't a boolean").into()),
    };
    Ok(Body {
        media_type: media_type(body.get("mediaType"))?,
        media_id: body_int(body, "mediaId")?
            .ok_or_else(|| super::Fallback::status(400, "mediaId is required."))?,
        tvdb_id: body_int(body, "tvdbId")?,
        seasons,
        is4k: is4k && !service,
        service,
        server_id: body_int(body, "serverId")?.filter(|_| advanced),
        profile_id: body_int(body, "profileId")?,
        root_folder: opt_text(body, "rootFolder")?,
        language_profile_id: body_int(body, "languageProfileId")?,
        metadata_language_id: super::params::body_id_assign(body, "metadataLanguageId")?.value(),
        user_id: user_id.filter(|id| *id != 0),
        ignore_quota,
        tags: body.get("tags").map(|v| int_list(v, "tags")).transpose()?,
        is_auto_request: false,
        episode_selection: body.get("episodeSelection").cloned(),
    })
}

/// Whether they may choose where a request goes and with which options.
const fn may_route(user: &CurrentUser) -> bool {
    user.has_permission(MANAGE_REQUESTS | REQUEST_ADVANCED)
}

/// `POST /request`.
fn create<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        forward_on_err!(ctx.no_query());
        let user = forward_on_err!(ctx.authenticated(0));
        let raw = forward_on_err!(body_object(ctx));
        let body = forward_on_err!(parse_body(raw, may_route(user)));
        Box::pin(create_request(ctx, user, &body)).await
    })
}

/// `MediaRequest.request(body, user, { isAutoRequest: true })` for a job:
/// the same checks and writes as `POST /request` by the signed-in `ctx`
/// user, answered as that route would answer.
pub(super) async fn create_auto_request(ctx: &Ready<'_>, raw: &Map<String, Value>) -> Outcome {
    let user = forward_on_err!(ctx.authenticated(0));
    let mut body = forward_on_err!(parse_body(raw, false));
    body.is_auto_request = true;
    Box::pin(create_request(ctx, user, &body)).await
}

/// One media type's quota as `User.getQuota` reports it.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Quota {
    pub(super) limit: i64,
    pub(super) remaining: Option<i64>,
    pub(super) restricted: bool,
    /// The start of the quota window (Unix milliseconds), when it has one.
    window_start: Option<i64>,
}

impl Quota {
    /// The units of a request being edited that `used` already counts:
    /// none when it moves to another owner (their quota never counted it)
    /// or was created before the window, otherwise all it holds.
    pub(super) fn held_units(
        &self,
        owner_changing: bool,
        created_at: Option<&str>,
        units: i64,
    ) -> i64 {
        let in_window = self.window_start.is_none_or(|start| {
            created_at
                .and_then(crate::clock::parse_date_millis)
                .is_some_and(|created| created > start)
        });
        if !owner_changing && in_window {
            units
        } else {
            0
        }
    }

    /// Whether an edit of a request that already counts `held` units, to
    /// `units`, goes past the quota; the edits' `Series Quota exceeded.`.
    pub(super) fn edit_exceeds(&self, ignore_quota: bool, units: i64, held: i64) -> bool {
        !ignore_quota && self.limit != 0 && units > self.remaining.unwrap_or(0) + held
    }
}

/// A `defaultQuotas` value: a whole number or nothing.
fn default_quota(ctx: &Ready<'_>, path: &str) -> Result<Option<i64>, String> {
    match ctx.settings.get(&format!("/main/defaultQuotas/{path}")) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .map(Some)
            .ok_or_else(|| String::from("a fractional quota default")),
        Some(_) => Err(String::from("a quota default that is not a number")),
    }
}

/// `User.getQuota` for the user being requested for.
pub(super) async fn quotas(ctx: &Ready<'_>, rel: &UserRel) -> Result<(Quota, Quota), String> {
    let u = &rel.0;
    let bypass = has_any(u.permissions, MANAGE_USERS);
    let now = crate::clock::now_millis();
    let window = |days: Option<i64>| QuotaWindow::days_before(now, days);
    let pick = |own: Option<i64>, path: &str| -> Result<Option<i64>, String> {
        own.map_or_else(|| default_quota(ctx, path), |v| Ok(Some(v)))
    };
    let movie_limit = if bypass {
        0
    } else {
        pick(u.movie_quota_limit, "movie/quotaLimit")?.unwrap_or(0)
    };
    let movie_days = pick(u.movie_quota_days, "movie/quotaDays")?;
    let tv_limit = if bypass {
        0
    } else {
        pick(u.tv_quota_limit, "tv/quotaLimit")?.unwrap_or(0)
    };
    let tv_days = pick(u.tv_quota_days, "tv/quotaDays")?;
    let db = &ctx.state.db;
    let movie_used = if movie_limit == 0 {
        0
    } else {
        db.movie_quota_used(u.id, window(movie_days))
            .await
            .map_err(|e| format!("counting movie requests failed: {e:#}"))?
    };
    let tv_used = if tv_limit == 0 {
        0
    } else {
        db.tv_quota_used(u.id, window(tv_days))
            .await
            .map_err(|e| format!("summing tv requests failed: {e:#}"))?
    };
    let quota = |limit: i64, used: i64, days: Option<i64>| Quota {
        limit,
        remaining: (limit != 0).then(|| (limit - used).max(0)),
        restricted: limit != 0 && limit - used <= 0,
        window_start: days
            .filter(|d| *d != 0)
            .map(|d| crate::clock::local_days_before(&chrono::Local, now, d)),
    };
    Ok((
        quota(movie_limit, movie_used, movie_days),
        quota(tv_limit, tv_used, tv_days),
    ))
}

/// What requests made together use of the series quota: each season once,
/// in however many copies it is asked for, and no less than the largest of
/// them was charged. `requests` gives each one's units and seasons.
pub(super) fn press_units<'a>(requests: impl IntoIterator<Item = (i64, &'a [i64])>) -> i64 {
    let mut seasons: HashSet<i64> = HashSet::new();
    let mut charged = 0;
    for (units, list) in requests {
        charged = charged.max(units);
        seasons.extend(list);
    }
    charged.max(i64::try_from(seasons.len()).unwrap_or(i64::MAX))
}

/// What the request will be written with.
#[derive(Debug, Clone, Default)]
struct Routing {
    server_id: Option<i64>,
    profile_id: Option<i64>,
    root_folder: Option<String>,
    language_profile_id: Option<i64>,
    /// Only the requester's own choice: the server's setting is read when
    /// the request is sent, so it isn't copied here.
    metadata_language_id: Option<i64>,
    tags: Option<Vec<i64>>,
}

/// The requests a body asks for.
struct Asked {
    /// One per copy, the standard one first.
    bodies: Vec<Body>,
    /// Whether the user's targets chose the copies: one that has the title,
    /// or gets it already, is then left out.
    routed: bool,
}

/// One request for the copy the body names, when it names a server or asks
/// for 4K; otherwise one per target of the user it is for.
fn asked_for(ctx: &Ready<'_>, body: &Body, user: &UserRel) -> Result<Asked, &'static str> {
    let as_sent = || Asked {
        bodies: vec![body.clone()],
        routed: false,
    };
    if !body.service {
        if names_labelled(&ctx.settings, body.section(), body.server_id) {
            return Err(LABELLED_SERVER);
        }
        let servers = serviceslot::servers_in(ctx.settings.data(), body.section());
        if body.is4k || !servers.iter().any(serviceslot::opted_in) {
            return Ok(as_sent());
        }
    }
    if body.service {
        if body.episode_selection.is_some() {
            return Err(SEASONS_ONLY);
        }
        if !names_labelled(&ctx.settings, body.section(), body.server_id) {
            return Err("serverId must be a server with a version name.");
        }
        return Ok(as_sent());
    }
    // An id that is no server of this quality names none, so it is no reason
    // to leave the user's targets for the default server.
    if requested_server(&ctx.settings, body).is_some() {
        return Ok(as_sent());
    }
    let targets = requesttargets::effective(
        &ctx.settings,
        user.0.request_targets.as_deref(),
        body.media_type,
    );
    if targets == [Slot::Standard] {
        return Ok(as_sent());
    }
    if body.episode_selection.is_some() {
        return if targets.contains(&Slot::Standard) {
            Ok(as_sent())
        } else {
            Err(SEASONS_ONLY)
        };
    }
    Ok(Asked {
        bodies: targets
            .into_iter()
            .map(|slot| body.aimed_at(slot))
            .collect(),
        routed: true,
    })
}

/// The 400 for an ordinary request that names a labelled server.
pub(super) const LABELLED_SERVER: &str =
    "This server keeps a version of its own and only takes requests for that version.";

/// The 400 for an episode selection without the standard copy.
pub(super) const SEASONS_ONLY: &str =
    "Only the standard version takes requests for single episodes. Request whole seasons instead.";

/// Whether this is the id of a labelled server of `settings[section]`.
pub(super) fn names_labelled(
    settings: &crate::settings::Settings,
    section: &str,
    server_id: Option<i64>,
) -> bool {
    let servers = settings.get(section).and_then(Value::as_array);
    servers
        .zip(server_id)
        .is_some_and(|(servers, id)| serviceslot::labelled(servers, id).is_some())
}

/// The `serverId` asked for, when it is a configured server of the
/// request's kind and quality; anything else goes to the default server. A
/// service request always goes to the server it is for ([`asked_for`]
/// checked it).
fn requested_server(settings: &crate::settings::Settings, body: &Body) -> Option<i64> {
    if body.service {
        return body.server_id;
    }
    let id = body.server_id.filter(|id| *id >= 0)?;
    settings
        .get(body.section())
        .and_then(Value::as_array)?
        .iter()
        .any(|s| {
            s.get("id").and_then(Value::as_i64) == Some(id)
                && s.get("is4k").and_then(Value::as_bool) == Some(body.is4k)
        })
        .then_some(id)
}

/// The routing the body asks for, as far as the requester may choose it:
/// none of it unless they may make advanced requests, and none of it when
/// the server they picked was refused.
fn requested_routing(body: &Body, advanced: bool, server_id: Option<i64>) -> Routing {
    let asked_for_server = advanced && body.server_id.is_some_and(|id| id >= 0);
    let allowed = advanced && (!asked_for_server || server_id.is_some());
    Routing {
        server_id,
        profile_id: body.profile_id.filter(|_| allowed),
        root_folder: body.root_folder.clone().filter(|_| allowed),
        language_profile_id: body.language_profile_id.filter(|_| allowed),
        metadata_language_id: body
            .metadata_language_id
            .filter(|_| allowed && body.media_type != "movie"),
        tags: body.tags.clone().filter(|_| allowed),
    }
}

/// The most specific override rule of the server the request goes to (the
/// requested one, or the default for its kind and quality) that applies to
/// this title and user (`super::overriderule`).
async fn matching_rule(
    ctx: &Ready<'_>,
    body: &Body,
    details: &Value,
    anime: bool,
    user_id: i64,
    service_id: Option<i64>,
) -> Result<Option<OverrideRuleRow>, String> {
    let input = RuleInput {
        movie: body.media_type == "movie",
        is4k: body.is4k,
        service_id,
        details,
        anime,
        user_id,
    };
    overriderule::matching_rule(ctx, input).await
}

/// An override rule's values on top of the routing. An advanced requester
/// picked their values in the request modal, so the rule only fills in
/// what they left unset.
fn apply_rule(rule: &OverrideRuleRow, advanced: bool, routing: &mut Routing) -> Result<(), String> {
    let keep_root = advanced && routing.root_folder.as_ref().is_some_and(|r| !r.is_empty());
    let keep_profile = advanced && routing.profile_id.is_some_and(|p| p != 0);
    let keep_tags = advanced && routing.tags.is_some();
    let root = rule
        .root_folder
        .as_ref()
        .filter(|r| !keep_root && !r.is_empty());
    let profile = rule.profile_id.filter(|p| !keep_profile && *p != 0);
    let tags = rule.tags.as_ref().filter(|t| !keep_tags && !t.is_empty());
    if let Some(root) = root {
        routing.root_folder = Some(root.clone());
    }
    if let Some(profile) = profile {
        routing.profile_id = Some(profile);
    }
    if let Some(tags) = tags {
        let mut merged = routing.tags.clone().unwrap_or_default();
        merged.extend(overriderule::rule_numbers(tags)?);
        let mut unique: Vec<i64> = Vec::with_capacity(merged.len());
        for tag in merged {
            if !unique.contains(&tag) {
                unique.push(tag);
            }
        }
        routing.tags = Some(unique);
    }
    if root.is_some() || profile.is_some() || tags.is_some() {
        tracing::debug!("Override rule applied.");
    }
    Ok(())
}

/// An optional whole number from settings.
fn setting_int(server: &Value, key: &str) -> Result<Option<i64>, String> {
    match server.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .map(Some)
            .ok_or_else(|| format!("sonarr {key} isn't a whole number")),
    }
}

/// `applySonarrRequestDefaults` with `resolveSonarrSeriesRouting`.
fn sonarr_defaults(
    ctx: &Ready<'_>,
    body: &Body,
    anime: bool,
    routing: &mut Routing,
) -> Result<(), String> {
    let servers = ctx
        .settings
        .get("/sonarr")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let server = routing.server_id.map_or_else(
        || {
            servers.iter().find(|s| {
                truthy(s.get("isDefault"))
                    && s.get("is4k").and_then(Value::as_bool) == Some(body.is4k)
            })
        },
        |id| {
            servers
                .iter()
                .find(|s| s.get("id").and_then(Value::as_i64) == Some(id))
        },
    );
    let Some(server) = server else {
        return Ok(());
    };
    let anime_or = |anime_key: &str, key: &str| {
        if anime && truthy(server.get(anime_key)) {
            anime_key.to_owned()
        } else {
            key.to_owned()
        }
    };
    if routing.server_id.is_none() {
        routing.server_id = setting_int(server, "id")?;
    }
    if routing.profile_id.is_none() {
        routing.profile_id =
            setting_int(server, &anime_or("activeAnimeProfileId", "activeProfileId"))?;
    }
    if routing.root_folder.as_ref().is_none_or(String::is_empty) {
        routing.root_folder = match server.get(anime_or("activeAnimeDirectory", "activeDirectory"))
        {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err(String::from("a sonarr directory that isn't text")),
        };
    }
    if routing.language_profile_id.is_none() {
        routing.language_profile_id = setting_int(
            server,
            &anime_or("activeAnimeLanguageProfileId", "activeLanguageProfileId"),
        )?;
    }
    if routing.tags.is_none() {
        let key = if anime { "animeTags" } else { "tags" };
        routing.tags = Some(match server.get(key) {
            Some(v) if truthy(Some(v)) => int_list(v, "sonarr tags")?,
            _ => Vec::new(),
        });
    }
    Ok(())
}

/// The requests of the media row (as its `requests` relation loads them)
/// and the other request rows sharing its TMDB id, type and slot, each with
/// the status of its copy.
async fn same_title(
    ctx: &Ready<'_>,
    tmdb_id: i64,
    body: &Body,
) -> Result<Vec<Map<String, Value>>, String> {
    ctx.state
        .db
        .rows(
            &format!(
                r#"SELECT CAST(r."status" AS BIGINT) AS "status", r."isAutoRequest" AS "auto", CAST(r."requestedById" AS BIGINT) AS "user", CAST({} AS BIGINT) AS "copy" FROM "media_request" r INNER JOIN "media" m ON m."id" = r."mediaId" WHERE {} AND m."tmdbId" = ?1 AND m."mediaType" = ?2 ORDER BY r."id" ASC"#,
                crate::db::requested_copy_status("r"),
                body.slot().sql("r")
            ),
            &[
                Bind::Int(tmdb_id),
                Bind::Text(body.media_type.to_owned()),
            ],
        )
        .await
        .map_err(|e| format!("database: {e:#}"))
}

const ALREADY_REQUESTED: &str = "Request for this media already exists.";

/// The duplicate checks: an open movie request, or this user's own
/// auto-request for a title that isn't deleted.
fn duplicate(rows: &[Map<String, Value>], body: &Body, user_id: i64) -> Option<&'static str> {
    let int = |r: &Map<String, Value>, k: &str| r.get(k).and_then(Value::as_i64);
    // Any of them: an older finished request says nothing about a newer open
    // one.
    let open = |r: &Map<String, Value>| !matches!(int(r, "status"), Some(DECLINED | COMPLETED));
    if body.media_type == "movie" && rows.iter().any(open) {
        tracing::warn!("Duplicate request for media blocked");
        return Some(ALREADY_REQUESTED);
    }
    rows.iter()
        .any(|r| {
            int(r, "user") == Some(user_id)
                && truthy(r.get("auto"))
                && int(r, "copy") != Some(M_DELETED)
        })
        .then_some("Auto-request for this media and user already exists.")
}

/// `autoApprovalStatus`: approved, with the actor as modifier, when the
/// actor may auto-approve this kind of request.
const fn auto_approved(actor: &CurrentUser, movie: bool, four_k: bool) -> bool {
    let general = if four_k {
        AUTO_APPROVE_4K
    } else {
        AUTO_APPROVE
    };
    let specific = match (movie, four_k) {
        (true, true) => AUTO_APPROVE_4K_MOVIE,
        (true, false) => AUTO_APPROVE_MOVIE,
        (false, true) => AUTO_APPROVE_4K_TV,
        (false, false) => AUTO_APPROVE_TV,
    };
    actor.has_permission(general | specific | MANAGE_REQUESTS)
}

/// `buildSeasonRequestPlan`'s season list: requested seasons minus those
/// an active request or the library already covers.
fn plan_seasons(
    requested: &[i64],
    media: Option<&MediaRow>,
    requests: &[RequestRow],
    slot: Slot,
) -> Vec<i64> {
    let active: Vec<&RequestRow> = requests
        .iter()
        .filter(|r| r.slot() == slot && r.status != DECLINED && r.status != COMPLETED)
        .collect();
    let mut covered: Vec<i64> = active
        .iter()
        .flat_map(|r| r.seasons.iter().map(|s| s.season_number))
        .collect();
    let episode_seasons: Vec<i64> = active
        .iter()
        .flat_map(|r| r.episodes.iter().map(|x| x.season_number))
        .collect();
    if let Some(media) = media {
        for (number, status) in media.seasons_in(slot) {
            if status == M_AVAILABLE
                || (status == M_PROCESSING && !episode_seasons.contains(&number))
            {
                covered.push(number);
            }
        }
    }
    requested
        .iter()
        .copied()
        .filter(|s| {
            if covered.contains(s) {
                return false;
            }
            covered.push(*s);
            true
        })
        .collect()
}

/// The seasons asked for: `all` is every TMDB season with episodes but
/// specials; specials go unless enabled.
fn requested_seasons(ctx: &Ready<'_>, body: &Body, details: &Value) -> Result<Vec<i64>, String> {
    let list = match &body.seasons {
        Some(Seasons::List(list)) => list.clone(),
        Some(Seasons::All) => details
            .get("seasons")
            .and_then(Value::as_array)
            .ok_or_else(|| String::from("TMDB lists no seasons"))?
            .iter()
            .filter(|s| {
                s.get("season_number").and_then(Value::as_i64) != Some(0)
                    && s.get("episode_count").and_then(Value::as_i64).unwrap_or(0) > 0
            })
            .map(|s| {
                s.get("season_number")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| String::from("a season number that isn't whole"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        None => return Err(String::from("a series request needs seasons")),
    };
    if truthy(ctx.settings.get("/main/enableSpecialEpisodes")) {
        Ok(list)
    } else {
        Ok(list.into_iter().filter(|s| *s > 0).collect())
    }
}

/// The media row as the request will reference it, and how its JSON
/// starts. A service request moves neither of its statuses.
struct MediaPlan {
    existing: Option<MediaRow>,
    status: (i64, i64),
    tmdb_id: i64,
    tvdb_id: Option<i64>,
}

fn media_plan(
    existing: Option<MediaRow>,
    body: &Body,
    details: &Value,
) -> Result<MediaPlan, &'static str> {
    let found = details
        .get("id")
        .and_then(Value::as_i64)
        .unwrap_or(body.media_id);
    let tvdb = body.tvdb_id.or_else(|| {
        details
            .pointer("/external_ids/tvdb_id")
            .and_then(Value::as_i64)
    });
    if existing.as_ref().is_some_and(|m| m.status == M_BLOCKLISTED) {
        tracing::warn!("Request for media blocked due to being blocklisted");
        return Err("This media is blocklisted.");
    }
    Ok(MediaPlan {
        status: media_statuses(existing.as_ref(), body.slot()),
        existing,
        tmdb_id: found,
        tvdb_id: tvdb,
    })
}

/// The media row's two statuses once a request for this copy is made.
fn media_statuses(existing: Option<&MediaRow>, slot: Slot) -> (i64, i64) {
    let bump = |status: i64, four_k: bool| {
        if Slot::quality(four_k) == slot && (status == M_UNKNOWN || status == M_DELETED) {
            M_PENDING
        } else {
            status
        }
    };
    let (status, status4k) = existing.map_or((M_UNKNOWN, M_UNKNOWN), |m| (m.status, m.status4k));
    (bump(status, false), bump(status4k, true))
}

/// `Err` as the answer itself.
macro_rules! answer_on_err {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(why) => return Err(Outcome::forward(why)),
        }
    };
}

/// What a request needs from other servers, fetched before the lock is
/// taken. Nothing a request writes changes it.
struct LookedUp {
    actor: UserRel,
    request_user: UserRel,
    details: Value,
    /// The episodes an `episodeSelection` stands for.
    resolved: Option<Resolved>,
}

/// Everything `createRequest` decides before it writes.
struct Prepared {
    actor: UserRel,
    request_user: UserRel,
    plan: MediaPlan,
    approved: bool,
    ignore_quota: bool,
    media_requests: Vec<RequestRow>,
    /// The request the answer is about.
    lead: Part,
    /// Those made with it, for other copies.
    others: Vec<Part>,
    /// The episodes of an episode selection; `lead`'s, which is then alone.
    episodes: Option<EpisodePlan>,
}

/// One request to write: for one copy, with its own server's options.
struct Part {
    body: Body,
    routing: Routing,
    /// The seasons this copy still needs.
    seasons: Vec<i64>,
}

impl Prepared {
    /// Every request to write, the one the answer is about first.
    fn parts(&self) -> impl Iterator<Item = &Part> {
        std::iter::once(&self.lead).chain(&self.others)
    }
}

/// What an episode request is written with.
struct EpisodePlan {
    resolved: Resolved,
    episodes: Vec<CatalogEpisode>,
    units: i64,
    key: Option<String>,
    /// The active ongoing request this one replaces.
    replace: Option<RequestRow>,
}

/// A refused selection as the route answers it: `InvalidEpisodeSelectionError`
/// is a 400.
fn refused(ctx: &Ready<'_>, refused: Refused) -> Outcome {
    match refused {
        Refused::Invalid(message) => ctx.error(400, &message),
        Refused::Forward(why) => Outcome::forward(why),
    }
}

/// The checks of an `episodeSelection` once TMDB answered, and the
/// selection resolved: a watch-ahead past what the requester played of the
/// series in Jellyfin.
async fn resolved_selection(
    ctx: &Ready<'_>,
    body: &Body,
    details: &Value,
    request_user: i64,
) -> Result<Option<Resolved>, Outcome> {
    let Some(raw) = &body.episode_selection else {
        return Ok(None);
    };
    if body.media_type != "tv" || body.seasons.is_some() {
        return Err(ctx.error(
            400,
            "Episode selections are only valid for TV requests and cannot be combined with seasons.",
        ));
    }
    if !episodeselect::available(&ctx.settings, details) {
        return Err(ctx.error(
            409,
            "Episode requests require partial requests and the TVDB metadata provider.",
        ));
    }
    let selection = episodeselect::parse(raw).map_err(|r| refused(ctx, r))?;
    let catalog = episodeselect::catalog(ctx, body.media_id)
        .await
        .map_err(|r| refused(ctx, r))?;
    let progress = if let Selection::WatchAhead(_) = selection {
        watched(ctx, body, &catalog, request_user).await?
    } else {
        Progress::default()
    };
    episodeselect::resolve(selection, &catalog, specials(ctx), &progress)
        .map(Some)
        .map_err(|r| refused(ctx, r))
}

/// Where a watch-ahead starts: past what the requester played of the
/// series in Jellyfin, and not before where the watch-ahead request this
/// replaces had got to.
async fn watched(
    ctx: &Ready<'_>,
    body: &Body,
    catalog: &[CatalogEpisode],
    request_user: i64,
) -> Result<Progress, Outcome> {
    let Some(media) = answer_on_err!(existing_media(ctx, body).await) else {
        return Ok(Progress::default());
    };
    let series = if body.is4k {
        media.jellyfin_media_id4k.as_deref()
    } else {
        media.jellyfin_media_id.as_deref()
    };
    let requests = answer_on_err!(ctx
        .state
        .db
        .requests_of_media(media.id)
        .await
        .map_err(|e| format!("database: {e:#}")));
    let start = episodeselect::active(&requests, body.slot())
        .into_iter()
        .find_map(|r| recorded_start(r, request_user, catalog));
    episodeselect::played(ctx, request_user, series, catalog, start).await
}

/// The media row of the requested title.
async fn existing_media(ctx: &Ready<'_>, body: &Body) -> Result<Option<MediaRow>, String> {
    ctx.state
        .db
        .media_by_tmdb(body.media_id, body.media_type)
        .await
        .map_err(|e| format!("database: {e:#}"))
}

/// `settings.main.enableSpecialEpisodes`.
fn specials(ctx: &Ready<'_>) -> bool {
    truthy(ctx.settings.get("/main/enableSpecialEpisodes"))
}

/// `buildEpisodeRequestPlan` for a new request (replacing an ongoing one
/// is Node's).
fn episode_plan(
    ctx: &Ready<'_>,
    (user, request_user): (&CurrentUser, i64),
    body: &Body,
    p: (&MediaPlan, &[RequestRow], Quota, bool),
    resolved: Resolved,
) -> Result<EpisodePlan, Box<Outcome>> {
    let (plan, media_requests, tv_quota, ignore_quota) = p;
    let active = episodeselect::active(media_requests, body.slot());
    let rolling = matches!(resolved.kind, "after" | "watchAhead");
    let existing_rolling = active.iter().find(|r| {
        matches!(
            r.episode_selection_type.as_deref(),
            Some("after" | "watchAhead")
        )
    });
    let replace = if let (true, Some(existing)) = (rolling, existing_rolling) {
        if existing.requested_by_id != Some(request_user) && !user.has_permission(MANAGE_REQUESTS) {
            return Err(Box::new(ctx.error(
                409,
                "An ongoing episode request already exists for this series.",
            )));
        }
        Some((*existing).clone())
    } else {
        None
    };
    let replaced = replace.as_ref().map(|r| r.id);
    let coverage: Vec<&RequestRow> = active
        .iter()
        .copied()
        .filter(|r| Some(r.id) != replaced)
        .collect();
    let episodes =
        episodeselect::uncovered(&resolved, &coverage, plan.existing.as_ref(), body.is4k);
    if episodes.is_empty() && resolved.kind != "watchAhead" {
        return Err(Box::new(ctx.error(202, "No episodes available to request")));
    }
    let units = episodeselect::quota_units(&episodes);
    let remaining =
        tv_quota.remaining.unwrap_or(0) + replace.as_ref().map_or(0, |r| r.tv_quota_units);
    if !ignore_quota && tv_quota.limit != 0 && units > remaining {
        return Err(Box::new(ctx.error(403, "Series Quota exceeded.")));
    }
    Ok(EpisodePlan {
        key: rolling.then(|| episodeselect::lock_key(plan.tmdb_id, body.is4k)),
        resolved,
        episodes,
        units,
        replace,
    })
}

/// The requesting user: the signed-in one, or `userId` for those who may
/// request on behalf of others; then their permission to request.
async fn request_user(
    ctx: &Ready<'_>,
    user: &CurrentUser,
    body: &Body,
    actor: &UserRel,
) -> Result<UserRel, Outcome> {
    let request_user = match body.user_id {
        Some(_) if !has_all(user.permissions, MANAGE_USERS | MANAGE_REQUESTS) => {
            return Err(ctx.error(
                403,
                "You do not have permission to modify the request user.",
            ));
        }
        Some(uid) => match ctx.state.db.user_record(uid).await {
            Ok(Some(rel)) => rel,
            // `findOneOrFail` throws into the handler's catch.
            Ok(None) => return Err(ctx.error(500, "User not found.")),
            Err(e) => return Err(ctx.error(500, &crate::db::failure_message(&e))),
        },
        None => actor.clone(),
    };
    let movie = body.media_type == "movie";
    let needed = match (movie, body.is4k) {
        (true, true) => REQUEST_4K | REQUEST_4K_MOVIE,
        (true, false) => REQUEST | REQUEST_MOVIE,
        (false, true) => REQUEST_4K | REQUEST_4K_TV,
        (false, false) => REQUEST | REQUEST_TV,
    };
    if !has_any(request_user.0.permissions, needed) {
        let four = if body.is4k { "4K " } else { "" };
        let what = if movie { "movie" } else { "series" };
        return Err(ctx.error(
            403,
            &format!("You do not have permission to make {four}{what} requests."),
        ));
    }
    Ok(request_user)
}

/// The quota checks (their failures are 403s); whether the request
/// ignores the quota.
fn quota_checks(user: &CurrentUser, body: &Body, quota: Quota) -> Result<bool, &'static str> {
    let can_bypass = user.has_permission(MANAGE_REQUESTS);
    let ignore_quota = body.ignore_quota == Some(true) && can_bypass && quota.limit > 0;
    if !ignore_quota {
        if body.ignore_quota == Some(true) && !can_bypass {
            return Err("You do not have permission to bypass user quota limits.");
        }
        if quota.restricted {
            return Err(if body.media_type == "movie" {
                "Movie Quota exceeded."
            } else {
                "Series Quota exceeded."
            });
        }
    }
    Ok(ignore_quota)
}

/// Why a copy needs no request: the status and message to answer with when
/// no other one does either.
type Refusal = (u16, &'static str);

/// The seasons a request adds to its copy (none for a movie or an episode
/// selection), or why it isn't needed.
async fn needed(
    ctx: &Ready<'_>,
    body: &Body,
    details: &Value,
    (plan, media_requests): (&MediaPlan, &[RequestRow]),
    (user_id, routed): (i64, bool),
) -> Result<Result<Vec<i64>, Refusal>, Outcome> {
    let rows = answer_on_err!(same_title(ctx, plan.tmdb_id, body).await);
    if let Some(message) = duplicate(&rows, body, user_id) {
        return Ok(Err((409, message)));
    }
    if body.media_type == "movie" {
        // Asked for by name, an available copy can be requested again.
        let status = plan.existing.as_ref().map(|m| m.status_in(body.slot()));
        return Ok(match status.filter(|_| routed) {
            Some(M_PENDING | M_PROCESSING) => Err((409, ALREADY_REQUESTED)),
            Some(M_PARTIALLY_AVAILABLE | M_AVAILABLE) => {
                Err((409, "This media is already available."))
            }
            _ => Ok(Vec::new()),
        });
    }
    if body.episode_selection.is_some() {
        return Ok(Ok(Vec::new()));
    }
    let requested = answer_on_err!(requested_seasons(ctx, body, details));
    let seasons = plan_seasons(
        &requested,
        plan.existing.as_ref(),
        media_requests,
        body.slot(),
    );
    Ok(if seasons.is_empty() {
        Err((202, "No seasons available to request"))
    } else {
        Ok(seasons)
    })
}

/// The quota this request counts against, and whether it ignores it.
async fn checked_quota(
    ctx: &Ready<'_>,
    user: &CurrentUser,
    body: &Body,
    request_user: &UserRel,
) -> Result<(Quota, bool), Outcome> {
    let (movie_quota, tv_quota) = answer_on_err!(quotas(ctx, request_user).await);
    let quota = if body.media_type == "movie" {
        movie_quota
    } else {
        tv_quota
    };
    let ignore_quota = quota_checks(user, body, quota).map_err(|m| ctx.error(403, m))?;
    Ok((quota, ignore_quota))
}

/// The part of `createRequest` before the lock: who requests, and what
/// TMDB, TVDB and Jellyfin say about the title.
async fn look_up(ctx: &Ready<'_>, user: &CurrentUser, body: &Body) -> Result<LookedUp, Outcome> {
    let actor = answer_on_err!(current_user(ctx, user.id).await);
    let request_user = request_user(ctx, user, body, &actor).await?;
    // Refuses what no server takes before anyone is asked; `prepare` asks
    // again under the lock.
    asked_for(ctx, body, &request_user).map_err(|message| ctx.error(400, message))?;
    // A spent quota is refused without asking TMDB; `prepare` checks again
    // under the lock.
    checked_quota(ctx, user, body, &request_user).await?;
    let movie = body.media_type == "movie";
    let locale = main_locale(ctx);
    let details = if movie {
        ctx.state.tmdb.movie(body.media_id, &locale).await
    } else {
        ctx.state.tmdb.tv(body.media_id, &locale).await
    };
    let details = details.map_err(|e| episodeselect::tmdb_failed(ctx, movie, &e))?;
    let resolved = resolved_selection(ctx, body, &details, request_user.0.id).await?;
    Ok(LookedUp {
        actor,
        request_user,
        details,
        resolved,
    })
}

/// `createRequest` up to `persistPlan`: every check and decision that reads
/// what other requests hold. Runs under [`REQUEST_LOCK`], on the database
/// alone.
async fn prepare(
    ctx: &Ready<'_>,
    user: &CurrentUser,
    body: &Body,
    found: LookedUp,
) -> Result<Prepared, Outcome> {
    let LookedUp {
        actor,
        request_user,
        details,
        resolved,
    } = found;
    let movie = body.media_type == "movie";
    let Asked { bodies, routed } =
        asked_for(ctx, body, &request_user).map_err(|message| ctx.error(400, message))?;
    let (quota, ignore_quota) = checked_quota(ctx, user, body, &request_user).await?;
    let anime = super::tv::is_anime(&details);
    let db = &ctx.state.db;
    let existing = answer_on_err!(existing_media(ctx, body).await);
    let mut plan = media_plan(existing, body, &details).map_err(|m| ctx.error(403, m))?;
    let media_requests = match &plan.existing {
        Some(m) => answer_on_err!(db
            .requests_of_media(m.id)
            .await
            .map_err(|e| format!("database: {e:#}"))),
        None => Vec::new(),
    };
    let mut parts = Vec::with_capacity(bodies.len());
    let mut refusal = None;
    for body in bodies {
        let known = (&plan, media_requests.as_slice());
        match needed(ctx, &body, &details, known, (request_user.0.id, routed)).await? {
            Ok(seasons) => {
                let routing = routing(ctx, user, &body, (&details, anime), request_user.0.id);
                parts.push(Part {
                    routing: answer_on_err!(routing.await),
                    body,
                    seasons,
                });
            }
            Err(why) => refusal = refusal.or(Some(why)),
        }
    }
    let mut parts = parts.into_iter();
    let Some(lead) = parts.next() else {
        let (status, message) = refusal.unwrap_or((409, ALREADY_REQUESTED));
        return Err(ctx.error(status, message));
    };
    let others: Vec<Part> = parts.collect();
    plan.status = media_statuses(plan.existing.as_ref(), lead.body.slot());
    let episodes = match resolved {
        Some(resolved) => Some(
            episode_plan(
                ctx,
                (user, request_user.0.id),
                body,
                (&plan, &media_requests, quota, ignore_quota),
                resolved,
            )
            .map_err(|answer| *answer)?,
        ),
        None => None,
    };
    if !movie && episodes.is_none() {
        let seasons = std::iter::once(&lead).chain(&others);
        let units = press_units(seasons.map(|part| (0, part.seasons.as_slice())));
        if !ignore_quota && quota.limit != 0 && units > quota.remaining.unwrap_or(0) {
            return Err(ctx.error(403, "Series Quota exceeded."));
        }
    }
    Ok(Prepared {
        actor,
        request_user,
        plan,
        approved: auto_approved(user, movie, body.is4k),
        ignore_quota,
        media_requests,
        lead,
        others,
        episodes,
    })
}

/// The server and options a request is written with: what its requester may
/// choose, then the override rule that applies, then Sonarr's defaults.
async fn routing(
    ctx: &Ready<'_>,
    user: &CurrentUser,
    body: &Body,
    (details, anime): (&Value, bool),
    request_user: i64,
) -> Result<Routing, String> {
    let advanced = may_route(user);
    let server_id = requested_server(&ctx.settings, body);
    let mut routing = requested_routing(body, advanced, server_id);
    let rule = matching_rule(ctx, body, details, anime, request_user, server_id).await?;
    if let Some(rule) = rule {
        apply_rule(&rule, advanced, &mut routing)?;
    }
    if body.media_type != "movie" {
        sonarr_defaults(ctx, body, anime, &mut routing)?;
    }
    Ok(routing)
}

/// `MediaRequest.createRequest`: the checks, the writes, the insert hooks
/// and the entity as Node answers with it. Of requests for several copies
/// it is the first, the standard one's when that is among them.
async fn create_request(ctx: &Ready<'_>, user: &CurrentUser, body: &Body) -> Outcome {
    let found = match look_up(ctx, user, body).await {
        Ok(found) => found,
        Err(answer) => return answer,
    };
    let guard = REQUEST_LOCK.lock().await;
    // Use one snapshot for target expansion, routing and the insert hooks.
    let settings = match ctx.state.settings.current().await {
        Ok(s) => s,
        Err(err) => return Outcome::forward(format!("reading settings: {err:#}")),
    };
    let refreshed = Ready {
        settings,
        ..ctx.clone()
    };
    let ctx = &refreshed;
    let p = match prepare(ctx, user, body, found).await {
        Ok(p) => p,
        Err(answer) => return answer,
    };
    let media_head = forward_on_err!(
        existing_media_json(ctx, p.plan.existing.as_ref(), &p.media_requests).await
    );
    let requested_by = forward_on_err!(user_json(&p.request_user));
    let modified_by = if p.approved {
        Some(forward_on_err!(user_json(&p.actor)))
    } else {
        None
    };
    let status = if p.approved { APPROVED } else { PENDING };
    // Postgres's `int4` refuses a fraction and the save's transaction rolls
    // back: the new media row's `tvdbId` goes first, then the request's.
    if let Some(plan) = &p.episodes {
        if let Some(old) = &plan.replace {
            // The requester's JSON is built before any write.
            let people = (requested_by, modified_by);
            return replace_request(ctx, user, &p, (plan, old), media_head, people, guard).await;
        }
        if let Some(key) = &plan.key {
            // Node's insert breaks the unique index and its transaction
            // rolls back; nothing is written here.
            match episodeselect::ongoing_conflict(ctx, key, plan.resolved.kind, None).await {
                Ok(true) => return super::requestepisodes::conflict(ctx),
                Ok(false) => {}
                Err(e) => return Outcome::forward(format!("database: {e:#}")),
            }
        }
    }
    let written = write(ctx, &p, (status, p.approved.then_some(user.id))).await;
    let (request_ids, media_id) = match written {
        Ok(ids) => ids,
        Err(e) => {
            // The transaction rolled back (a catalog repeating a TVDB id,
            // say); the catch answers with the error's message.
            tracing::error!("creating the request failed: {e:#}");
            return ctx.error(500, &crate::db::failure_message(&e));
        }
    };
    let media_now = fail_on_err!(ctx, media_row(ctx, media_id).await);
    let mut media_json = after_save_media_json(ctx, media_head, &media_now);
    // The answer and the insert hooks see the saved entities as they are
    // in memory: a new media row's `tvdbId` and the request's routing as
    // sent, where a read would `parseInt` them. A `tvdbId` another row
    // holds wasn't saved, and the answer shows none.
    let saved_tvdb = p.plan.tvdb_id.filter(|t| media_now.tvdb_id == Some(*t));
    if let (None, Some(tvdb), Value::Object(media)) =
        (&p.plan.existing, saved_tvdb, &mut media_json)
    {
        media.insert(String::from("tvdbId"), Value::from(tvdb));
    }
    let lc = Lc {
        state: Arc::clone(&ctx.shared),
        settings: Arc::clone(&ctx.settings),
    };
    let mut entities: Vec<Entity> = Vec::with_capacity(request_ids.len());
    for (id, part) in request_ids.into_iter().zip(p.parts()) {
        let mut entity = match lc.load(id).await {
            Ok(Some(entity)) => entity,
            Ok(None) => return ctx.error(500, "the new request vanished"),
            Err(e) => return ctx.error(500, &format!("loading the new request failed: {e:#}")),
        };
        entity.row.server_id = part.routing.server_id;
        entity.row.profile_id = part.routing.profile_id;
        entity.row.language_profile_id = part.routing.language_profile_id;
        entity.row.metadata_language_id = part.routing.metadata_language_id;
        entity.media = Some(media_now.clone());
        entity.requested_by = Some(p.request_user.clone());
        entity.modified_by = p.approved.then(|| p.actor.clone());
        entities.push(entity);
    }
    let episode_rows = entities
        .first()
        .map(|entity| entity.row.episodes.clone())
        .unwrap_or_default();
    // The requests are committed, so the next one counts them. The hooks may
    // wait for Radarr or Sonarr, and make no claim of their own: they move
    // on the statuses of these requests, unless one is replaced meanwhile,
    // and of their title.
    let _deliveries = lc.state.sends.deliveries(&entities);
    drop(guard);
    lc.after_insert(&mut entities).await;
    let Some(entity) = entities.first() else {
        return ctx.error(500, "the new request vanished");
    };
    let mut draft = Draft::default();
    draft.put("type", Value::from(body.media_type));
    draft.put("media", media_json);
    draft.put("requestedBy", requested_by);
    draft.put("status", Value::from(entity.row.status));
    if let Some(modified_by) = modified_by {
        draft.put("modifiedBy", modified_by);
    }
    let episodes = p.episodes.as_ref().map(|plan| {
        (
            plan,
            episodeselect::episodes_json(&plan.episodes, status, &episode_rows),
        )
    });
    ctx.json_with(201, &request_json(draft, &entity.row, &p, episodes))
}

/// `persistEpisodeReplacement`: the active ongoing request takes the new
/// selection (its routing where the new one has a value, the requester,
/// the status unless already approved), its episodes are replaced, and
/// the update hooks run when the row changed. `people` is the
/// `requestedBy` and `modifiedBy` JSON; `guard` is let go before the hooks.
async fn replace_request(
    ctx: &Ready<'_>,
    user: &CurrentUser,
    p: &Prepared,
    (plan, old): (&EpisodePlan, &RequestRow),
    media_head: Option<Map<String, Value>>,
    (requested_by, modified_by): (Value, Option<Value>),
    guard: tokio::sync::MutexGuard<'static, ()>,
) -> Outcome {
    let assigned = if p.approved { APPROVED } else { PENDING };
    let status = if old.status == APPROVED {
        APPROVED
    } else {
        assigned
    };
    let routing = &p.lead.routing;
    let mut sets: Vec<(&'static str, Bind)> = Vec::new();
    if let Some(v) = routing.server_id.filter(|v| old.server_id != Some(*v)) {
        sets.push(("serverId", Bind::Int(v)));
    }
    if let Some(v) = routing.profile_id.filter(|v| old.profile_id != Some(*v)) {
        sets.push(("profileId", Bind::Int(v)));
    }
    if let Some(v) = routing
        .root_folder
        .as_ref()
        .filter(|v| old.root_folder.as_ref() != Some(*v))
    {
        sets.push(("rootFolder", Bind::Text(v.clone())));
    }
    if let Some(v) = routing
        .language_profile_id
        .filter(|v| old.language_profile_id != Some(*v))
    {
        sets.push(("languageProfileId", Bind::Int(v)));
    }
    // Unlike the routing above, the replacement's own choice stands: none
    // drops an earlier one, so the server's setting applies again.
    if routing.metadata_language_id != old.metadata_language_id {
        sets.push((
            "metadataLanguageId",
            Bind::OptInt(routing.metadata_language_id),
        ));
    }
    if let Some(tags) = routing.tags.as_ref().map(|t| tags_text(t)) {
        if old.tags.as_ref() != Some(&tags) {
            sets.push(("tags", Bind::Text(tags)));
        }
    }
    if old.requested_by_id != Some(p.request_user.0.id) {
        sets.push(("requestedById", Bind::Int(p.request_user.0.id)));
    }
    if old.status != status {
        sets.push(("status", Bind::Int(status)));
    }
    if p.approved {
        if old.modified_by_id != Some(user.id) {
            sets.push(("modifiedById", Bind::Int(user.id)));
        }
    } else if old.modified_by_id.is_none() {
        // `TypeORM` counts an unset relation as changed.
        sets.push(("modifiedById", Bind::OptInt(None)));
    }
    let chosen = Resolved {
        episodes: plan.episodes.clone(),
        ..plan.resolved.clone()
    };
    sets.extend(super::requestepisodes::episode_columns(
        old,
        &chosen,
        plan.key.as_deref(),
    ));
    let written = replace_writes(ctx, p, old, &sets, (&plan.episodes, status)).await;
    if let Err(e) = written {
        tracing::error!("replacing request {} failed: {e:#}", old.id);
        return ctx.error(500, &crate::db::failure_message(&e));
    }
    if !sets.is_empty() {
        // The update hooks below send the new selection.
        ctx.shared.sends.supersede(old.id);
    }
    let media_id = old.media_id.unwrap_or_default();
    let media_now = fail_on_err!(ctx, media_row(ctx, media_id).await);
    let media_json = after_save_media_json(ctx, media_head, &media_now);
    let lc = Lc {
        state: Arc::clone(&ctx.shared),
        settings: Arc::clone(&ctx.settings),
    };
    let mut entity = match lc.load(old.id).await {
        Ok(Some(entity)) => entity,
        Ok(None) => return ctx.error(500, "the request vanished"),
        Err(e) => return ctx.error(500, &format!("loading the request failed: {e:#}")),
    };
    let fresh = entity.row.clone();
    drop(guard);
    if !sets.is_empty() {
        // The update hooks see the routing as assigned in memory.
        entity.row.server_id = routing.server_id.or(entity.row.server_id);
        entity.row.profile_id = routing.profile_id.or(entity.row.profile_id);
        entity.row.language_profile_id = routing
            .language_profile_id
            .or(entity.row.language_profile_id);
        entity.row.metadata_language_id = routing.metadata_language_id;
        entity.media = Some(media_now);
        lc.after_update(&mut entity).await;
    }
    let mut out = Map::new();
    super::request::columns(&mut out, old);
    let updated = !sets.is_empty();
    let number = |v: Option<i64>| v.map(Value::from);
    let given = |key: &str, value: Option<Value>, out: &mut Map<String, Value>| {
        if let Some(value) = value {
            out.insert(key.to_owned(), value);
        }
    };
    out.insert(String::from("status"), Value::from(status));
    if updated {
        out.insert(
            String::from("updatedAt"),
            fresh.updated_at.as_deref().map_or(Value::Null, Value::from),
        );
    }
    let r = &plan.resolved;
    out.insert(String::from("episodeSelectionType"), Value::from(r.kind));
    out.insert(String::from("episodeStartTvdbId"), Value::from(r.start));
    for (key, value) in [
        ("episodeEndTvdbId", number(r.end)),
        ("watchAheadCount", number(r.watch_ahead)),
        (
            "ongoingEpisodeRequestKey",
            plan.key.as_deref().map(Value::from),
        ),
    ] {
        match value {
            Some(value) => {
                out.insert(key.to_owned(), value);
            }
            None if updated => {
                out.insert(key.to_owned(), Value::Null);
            }
            None => {
                out.shift_remove(key);
            }
        }
    }
    out.insert(String::from("tvQuotaUnits"), Value::from(plan.units));
    given("serverId", routing.server_id.map(Value::from), &mut out);
    given("profileId", routing.profile_id.map(Value::from), &mut out);
    given(
        "rootFolder",
        routing.root_folder.clone().map(Value::from),
        &mut out,
    );
    given(
        "languageProfileId",
        routing.language_profile_id.map(Value::from),
        &mut out,
    );
    out.insert(
        String::from("metadataLanguageId"),
        routing
            .metadata_language_id
            .map_or(Value::Null, Value::from),
    );
    given(
        "tags",
        routing
            .tags
            .as_ref()
            .map(|t| Value::Array(t.iter().copied().map(Value::from).collect())),
        &mut out,
    );
    out.insert(String::from("media"), media_json);
    out.insert(String::from("requestedBy"), requested_by);
    out.insert(String::from("seasons"), Value::Array(Vec::new()));
    out.insert(
        String::from("episodes"),
        episodeselect::episodes_json(&plan.episodes, status, &fresh.episodes),
    );
    out.insert(
        String::from("seasonCount"),
        Value::from(i64::try_from(old.seasons.len()).unwrap_or(i64::MAX)),
    );
    if let Some(modified_by) = modified_by {
        out.insert(String::from("modifiedBy"), modified_by);
    }
    ctx.json_with(201, &Value::Object(out))
}

/// The `tags` column transformer's `to`.
fn tags_text(tags: &[i64]) -> String {
    let joined = tags
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    if joined.is_empty() {
        String::from("none")
    } else {
        joined
    }
}

/// The writes of a replacement: the media's status, the old episodes out,
/// the row's changed columns, the new episodes and the seasons let go.
async fn replace_writes(
    ctx: &Ready<'_>,
    p: &Prepared,
    old: &RequestRow,
    sets: &[(&'static str, Bind)],
    (episodes, status): (&[CatalogEpisode], i64),
) -> anyhow::Result<()> {
    let mut tx = Tx::begin(&ctx.state.db).await?;
    let db = &mut tx;
    if let Some(m) = &p.plan.existing {
        update_media(db, m, &p.plan).await?;
    }
    db.execute(
        r#"DELETE FROM "episode_request" WHERE "requestId" = ?1"#,
        &[Bind::Int(old.id)],
    )
    .await?;
    if !sets.is_empty() {
        let mut binds: Vec<Bind> = sets.iter().map(|(_, b)| b.clone()).collect();
        let assignments: Vec<String> = sets
            .iter()
            .enumerate()
            .map(|(i, (column, _))| format!(r#""{column}" = ?{}"#, i + 1))
            .collect();
        binds.push(Bind::Int(old.id));
        db.execute(
            &format!(
                r#"UPDATE "media_request" SET {}, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?{}"#,
                assignments.join(", "),
                binds.len()
            ),
            &binds,
        )
        .await?;
    }
    episodeselect::insert_episodes(&mut Exec::Tx(db), old.id, episodes, status).await?;
    for season in &old.seasons {
        db.execute(
            r#"UPDATE "season_request" SET "requestId" = NULL, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?1"#,
            &[Bind::Int(season.id)],
        )
        .await?;
    }
    tx.commit().await
}

/// The media as the response prints it after the save: the loaded JSON
/// with the saved TVDB id and statuses, or the inserted row's.
fn after_save_media_json(
    ctx: &Ready<'_>,
    head: Option<Map<String, Value>>,
    media_now: &MediaRow,
) -> Value {
    head.map_or_else(
        || {
            inserted_media_json(
                media_now,
                &ctx.settings,
                &["tmdbId", "tvdbId", "status", "status4k", "mediaType"],
            )
        },
        |mut head| {
            head.insert(
                String::from("tvdbId"),
                media_now.tvdb_id.map_or(Value::Null, Value::from),
            );
            head.insert(String::from("status"), Value::from(media_now.status));
            head.insert(String::from("status4k"), Value::from(media_now.status4k));
            head.insert(
                String::from("updatedAt"),
                media_now
                    .updated_at
                    .as_deref()
                    .map_or(Value::Null, Value::from),
            );
            Value::Object(head)
        },
    )
}

/// The rest of the new request's JSON after `type`, `media`,
/// `requestedBy`, `status` and `modifiedBy`.
fn request_json(
    mut draft: Draft,
    row: &RequestRow,
    p: &Prepared,
    episodes: Option<(&EpisodePlan, Value)>,
) -> Value {
    let Part { body, routing, .. } = &p.lead;
    draft.put("is4k", Value::Bool(body.is4k));
    if body.service {
        draft.put("isServiceRequest", Value::Bool(true));
    }
    if let Some(group) = &row.request_group {
        draft.put("requestGroup", Value::from(group.as_str()));
    }
    draft.set("serverId", routing.server_id.map(Value::from));
    draft.set("profileId", routing.profile_id.map(Value::from));
    draft.set("rootFolder", routing.root_folder.clone().map(Value::from));
    draft.set(
        "languageProfileId",
        routing.language_profile_id.map(Value::from),
    );
    draft.set(
        "metadataLanguageId",
        routing.metadata_language_id.map(Value::from),
    );
    draft.set(
        "tags",
        routing
            .tags
            .as_ref()
            .map(|t| Value::Array(t.iter().copied().map(Value::from).collect())),
    );
    draft.put("isAutoRequest", Value::Bool(body.is_auto_request));
    draft.put("ignoreQuota", Value::Bool(p.ignore_quota));
    if let Some((plan, list)) = episodes {
        let r = &plan.resolved;
        draft.put("seasons", Value::Array(Vec::new()));
        draft.put("episodes", list);
        draft.put("episodeSelectionType", Value::from(r.kind));
        draft.put("episodeStartTvdbId", Value::from(r.start));
        draft.set("episodeEndTvdbId", r.end.map(Value::from));
        draft.set("watchAheadCount", r.watch_ahead.map(Value::from));
        draft.set(
            "ongoingEpisodeRequestKey",
            plan.key.as_deref().map(Value::from),
        );
        draft.put("tvQuotaUnits", Value::from(plan.units));
    } else if body.media_type == "tv" {
        let text = |v: &Option<String>| v.as_deref().map_or(Value::Null, Value::from);
        let season_list: Vec<Value> = row
            .seasons
            .iter()
            .map(|s| {
                let mut out = Map::new();
                out.insert(String::from("seasonNumber"), Value::from(s.season_number));
                out.insert(String::from("status"), Value::from(s.status));
                out.insert(String::from("id"), Value::from(s.id));
                out.insert(String::from("createdAt"), text(&s.created_at));
                out.insert(String::from("updatedAt"), text(&s.updated_at));
                Value::Object(out)
            })
            .collect();
        draft.put("seasons", Value::Array(season_list));
        draft.put("episodes", Value::Array(Vec::new()));
        draft.put("tvQuotaUnits", Value::from(row.tv_quota_units));
    }
    let mut stored = Map::new();
    super::request::columns(&mut stored, row);
    draft.after_insert(&REQUEST_COLUMNS, &stored);
    draft.json()
}

/// The loaded media's JSON before the save: columns, `requests` (each with
/// its own media and users, as eager relations nest) and `seasons`. The
/// other requests' users go through `User.filter()`: the requester isn't
/// owed their email or Plex id (as for `mediaInfo`, GHSA-xc6j-6p6h-p799).
async fn existing_media_json(
    ctx: &Ready<'_>,
    media: Option<&MediaRow>,
    requests: &[RequestRow],
) -> Result<Option<Map<String, Value>>, String> {
    let Some(media) = media else {
        return Ok(None);
    };
    let mut user_ids = Vec::new();
    for r in requests {
        user_ids.extend(r.requested_by_id);
        user_ids.extend(r.modified_by_id);
    }
    let related = Related::load(ctx, &[media.id], &user_ids, false).await?;
    let Value::Object(mut out) =
        crate::media::media_json(media, &ctx.settings, related.downloads(), false)
    else {
        return Err(String::from("media_json is not an object"));
    };
    let mut list = Vec::with_capacity(requests.len());
    for r in requests {
        let mut item = Map::new();
        super::request::columns(&mut item, r);
        item.insert(
            String::from("media"),
            related.media_json(ctx, r.media_id, false),
        );
        item.insert(
            String::from("requestedBy"),
            related.public_user_json(r.requested_by_id)?,
        );
        item.insert(
            String::from("modifiedBy"),
            related.public_user_json(r.modified_by_id)?,
        );
        item.insert(
            String::from("seasons"),
            super::request::seasons_json(&r.seasons),
        );
        item.insert(
            String::from("episodes"),
            super::request::episodes_json(&r.episodes),
        );
        item.insert(
            String::from("seasonCount"),
            super::request::count_of(&r.seasons),
        );
        list.push(Value::Object(item));
    }
    out.insert(String::from("requests"), Value::Array(list));
    out.insert(
        String::from("seasons"),
        Value::Array(
            media
                .seasons
                .iter()
                .map(crate::media::season_json)
                .collect(),
        ),
    );
    Ok(Some(out))
}

/// What the plan changes on a stored media row. Only the changed status is
/// written: the hooks of a request in the other quality may be saving
/// theirs. A series stored without a TVDB id gets the request's (the one
/// picked there, or TMDB's) as a new row does, since Sonarr is sent the
/// request by it; not one another row already has.
async fn update_media(db: &mut Tx, media: &MediaRow, plan: &MediaPlan) -> anyhow::Result<()> {
    for (column, before, after) in [
        ("status", media.status, plan.status.0),
        ("status4k", media.status4k, plan.status.1),
    ] {
        if before != after {
            db.execute(
                &format!(
                    r#"UPDATE "media" SET "{column}" = ?1, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2"#
                ),
                &[Bind::Int(after), Bind::Int(media.id)],
            )
            .await?;
        }
    }
    if media.media_type != "tv" || media.tvdb_id.is_some() {
        return Ok(());
    }
    let free = crate::dbtx::free_tvdb_id(&mut Exec::Tx(db), media.tmdb_id, plan.tvdb_id).await?;
    if let Some(id) = free {
        db.execute(
            r#"UPDATE "media" SET "tvdbId" = ?1, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2"#,
            &[Bind::Int(id), Bind::Int(media.id)],
        )
        .await?;
    }
    Ok(())
}

/// `persistPlan`: the media row (inserted, or its status saved), and each
/// request with its seasons, all in one transaction. Returns the request
/// ids in the order of `p.parts()`, and the media id.
async fn write(
    ctx: &Ready<'_>,
    p: &Prepared,
    (status, modified_by): (i64, Option<i64>),
) -> anyhow::Result<(Vec<i64>, i64)> {
    // `dataSource.transaction` around the media and request saves.
    let mut tx = Tx::begin(&ctx.state.db).await?;
    let plan = &p.plan;
    let media_id = match &plan.existing {
        None => {
            insert_media_in(
                &mut Exec::Tx(&mut tx),
                p.lead.body.media_type,
                (plan.tmdb_id, plan.tvdb_id),
                plan.status,
            )
            .await?
        }
        Some(m) => {
            update_media(&mut tx, m, plan).await?;
            m.id
        }
    };
    let group = (!p.others.is_empty()).then(super::settings_main::uuid_v4);
    let mut ids = Vec::new();
    for part in p.parts() {
        let ends = (status, modified_by, group.as_deref());
        ids.push(write_part(&mut tx, p, part, media_id, ends).await?);
    }
    tx.commit().await?;
    Ok((ids, media_id))
}

/// One request row with its seasons or episodes; its id.
async fn write_part(
    db: &mut Tx,
    p: &Prepared,
    Part {
        body,
        routing,
        seasons,
    }: &Part,
    media_id: i64,
    (status, modified_by, group): (i64, Option<i64>, Option<&str>),
) -> anyhow::Result<i64> {
    let episodes = p.episodes.as_ref();
    let units = episodes.map_or_else(
        || i64::try_from(seasons.len()).unwrap_or(i64::MAX),
        |e| e.units,
    );
    let request_id = Exec::Tx(db)
        .scalar(
            &format!(
                r#"INSERT INTO "media_request" ("status", "createdAt", "updatedAt", "type", "tvQuotaUnits", "is4k", "serverId", "profileId", "rootFolder", "languageProfileId", "tags", "isAutoRequest", "ignoreQuota", "mediaId", "requestedById", "modifiedById", "episodeSelectionType", "episodeStartTvdbId", "episodeEndTvdbId", "watchAheadCount", "ongoingEpisodeRequestKey", "metadataLanguageId", "isServiceRequest", "requestGroup") VALUES (?1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22){RETURNING_ID}"#
            ),
            &[
                Bind::Int(status),
                Bind::Text(body.media_type.to_owned()),
                Bind::Int(units),
                Bind::Bool(body.is4k),
                Bind::OptInt(routing.server_id),
                Bind::OptInt(routing.profile_id),
                Bind::OptText(routing.root_folder.clone()),
                Bind::OptInt(routing.language_profile_id),
                Bind::OptText(routing.tags.as_deref().map(tags_text)),
                Bind::Bool(body.is_auto_request),
                Bind::Bool(p.ignore_quota),
                Bind::Int(media_id),
                Bind::Int(p.request_user.0.id),
                Bind::OptInt(modified_by),
                Bind::OptText(episodes.map(|e| e.resolved.kind.to_owned())),
                Bind::OptInt(episodes.map(|e| e.resolved.start)),
                Bind::OptInt(episodes.and_then(|e| e.resolved.end)),
                Bind::OptInt(episodes.and_then(|e| e.resolved.watch_ahead)),
                Bind::OptText(episodes.and_then(|e| e.key.clone())),
                Bind::OptInt(routing.metadata_language_id),
                Bind::Bool(body.service),
                Bind::OptText(group.map(str::to_owned)),
            ],
        )
        .await?;
    if let Some(plan) = episodes {
        episodeselect::insert_episodes(&mut Exec::Tx(db), request_id, &plan.episodes, status)
            .await?;
    }
    for season in seasons {
        db.execute(
            r#"INSERT INTO "season_request" ("seasonNumber", "status", "createdAt", "updatedAt", "requestId") VALUES (?1, ?2, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?3)"#,
            &[Bind::Int(*season), Bind::Int(status), Bind::Int(request_id)],
        )
        .await?;
    }
    Ok(request_id)
}

#[cfg(test)]
mod targettests;

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    use super::*;
    use anyhow::Context;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use crate::dbtx::scratch::{self, ints};
    use crate::routes::testkit::Kit;

    /// Far longer than an answer that waits for nobody takes.
    const PATIENCE: std::time::Duration = std::time::Duration::from_secs(20);

    fn routed_body(value: &Value) -> Result<Body, String> {
        value
            .as_object()
            .and_then(|map| parse_body(map, true).ok())
            .ok_or_else(|| String::from("the body didn't parse"))
    }

    #[test]
    fn only_advanced_requesters_route_their_request() -> Result<(), String> {
        let body = routed_body(&json!({
            "mediaType": "tv", "mediaId": 1, "serverId": 3, "profileId": 4,
            "rootFolder": "/x", "languageProfileId": 5, "metadataLanguageId": 6,
            "tags": [7]
        }))?;
        let plain = requested_routing(&body, false, None);
        assert_eq!(plain.server_id, None);
        assert_eq!(plain.profile_id, None, "no profile");
        assert_eq!(plain.root_folder, None, "no root folder");
        assert_eq!(plain.language_profile_id, None, "no language profile");
        assert_eq!(plain.metadata_language_id, None, "no metadata language");
        assert_eq!(plain.tags, None, "no tags");
        let advanced = requested_routing(&body, true, Some(3));
        assert_eq!(advanced.server_id, Some(3));
        assert_eq!(advanced.profile_id, Some(4));
        assert_eq!(advanced.root_folder.as_deref(), Some("/x"));
        assert_eq!(advanced.language_profile_id, Some(5));
        assert_eq!(advanced.metadata_language_id, Some(6));
        assert_eq!(advanced.tags, Some(vec![7]));
        let refused = requested_routing(&body, true, None);
        assert_eq!(refused.server_id, None, "a refused server");
        assert_eq!(refused.profile_id, None, "takes the options with it");
        assert_eq!(refused.tags, None, "tags too");
        let no_server = routed_body(&json!({"mediaType": "movie", "mediaId": 1, "profileId": 4}))?;
        assert_eq!(
            requested_routing(&no_server, true, None).profile_id,
            Some(4),
            "no server asked for keeps the options"
        );
        Ok(())
    }

    #[test]
    fn rules_fill_in_what_advanced_requesters_left_unset() {
        let rule = OverrideRuleRow {
            profile_id: Some(9),
            root_folder: Some(String::from("/rule")),
            tags: Some(String::from("1,2")),
            ..Default::default()
        };
        let mut plain = Routing::default();
        assert!(apply_rule(&rule, false, &mut plain).is_ok());
        assert_eq!(plain.profile_id, Some(9));
        assert_eq!(plain.root_folder.as_deref(), Some("/rule"));
        assert_eq!(plain.tags, Some(vec![1, 2]));
        let mut picked = Routing {
            profile_id: Some(4),
            tags: Some(Vec::new()),
            ..Routing::default()
        };
        assert!(apply_rule(&rule, true, &mut picked).is_ok());
        assert_eq!(picked.profile_id, Some(4), "the picked profile stays");
        assert_eq!(
            picked.tags,
            Some(Vec::new()),
            "picked tags, even none, stay"
        );
        assert_eq!(
            picked.root_folder.as_deref(),
            Some("/rule"),
            "an unset root folder comes from the rule"
        );
    }

    #[test]
    fn an_edit_may_reuse_its_own_units() {
        let tv = Quota {
            limit: 2,
            remaining: Some(1),
            restricted: false,
            window_start: None,
        };
        assert!(!tv.edit_exceeds(false, 2, 1), "one more season fits");
        assert!(tv.edit_exceeds(false, 3, 1), "two more do not");
        assert!(!tv.edit_exceeds(true, 3, 1), "ignoreQuota");
        let spent = Quota {
            limit: 1,
            remaining: Some(0),
            restricted: true,
            window_start: None,
        };
        assert!(!spent.edit_exceeds(false, 1, 1), "keeping its own season");
        assert!(
            spent.edit_exceeds(false, 2, 1),
            "growing past a spent quota"
        );
        assert!(!Quota::default().edit_exceeds(false, 9, 0), "no limit");
    }

    #[test]
    fn an_edit_reuses_only_the_units_the_quota_counted() {
        let start = crate::clock::parse_date_millis("2026-10-01T00:00:00.000Z");
        let windowed = Quota {
            limit: 2,
            remaining: Some(0),
            restricted: true,
            window_start: start,
        };
        let inside = Some("2026-10-05T00:00:00.000Z");
        let before = Some("2026-09-05T00:00:00.000Z");
        assert_eq!(windowed.held_units(false, inside, 2), 2, "counted");
        assert_eq!(
            windowed.held_units(false, before, 2),
            0,
            "before the window"
        );
        assert_eq!(windowed.held_units(true, inside, 2), 0, "a new owner");
        assert_eq!(
            Quota::default().held_units(false, before, 2),
            2,
            "no window"
        );
    }

    #[test]
    fn seasons_left_to_request() {
        let season = |id: i64, status: i64| crate::db::SeasonRow {
            id,
            season_number: id,
            status,
            status4k: M_UNKNOWN,
            created_at: None,
            updated_at: None,
            media_id: None,
        };
        let media = MediaRow {
            seasons: vec![season(1, M_AVAILABLE), season(2, M_PROCESSING)],
            ..MediaRow::default()
        };
        assert_eq!(
            plan_seasons(&[1, 1, 2, 2, 3, 3], Some(&media), &[], Slot::Standard),
            vec![3],
            "available and processing seasons are covered"
        );
        assert_eq!(
            plan_seasons(&[1, 2, 3], Some(&media), &[], Slot::Uhd),
            vec![1, 2, 3],
            "4K looks at the 4K status"
        );
    }

    #[test]
    fn body_shapes() {
        let Value::Object(ok) = json!({"mediaType": "tv", "mediaId": 5, "is4k": false, "seasons": "all", "userId": null})
        else {
            return;
        };
        let body = parse_body(&ok, true);
        assert_eq!(
            body.as_ref().ok().map(|b| (b.seasons.clone(), b.user_id)),
            Some((Some(Seasons::All), None)),
            "all seasons, no user"
        );
        let Value::Object(no_4k) = json!({"mediaType": "movie", "mediaId": 5}) else {
            return;
        };
        assert_eq!(
            parse_body(&no_4k, true).ok().map(|b| b.is4k),
            Some(false),
            "without is4k it isn't 4K"
        );
    }

    /// Three users: 2 is auto-approved, 3 and 4 only request; 4 may request
    /// one movie.
    const USERS: [&str; 3] = [
        r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (2, 'two@example.test', '', 160)"#,
        r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (3, 'three@example.test', '', 32)"#,
        r#"INSERT INTO "user" ("id", "email", "avatar", "permissions", "movieQuotaLimit") VALUES (4, 'four@example.test', '', 32, 1)"#,
    ];
    const AUTO_APPROVED: (i64, i64) = (2, 160);
    const ONE_MOVIE: (i64, i64) = (4, 32);

    async fn kit_with(tag: &str, settings: Value) -> anyhow::Result<(scratch::Scratch, Kit)> {
        let scratch = scratch::sqlite(tag).await?;
        scratch::run(&scratch.db, &USERS).await?;
        let kit = Kit::new(tag, scratch.db.clone(), settings)?;
        kit.state
            .settings
            .update(|doc| *doc = kit.settings.data().clone())
            .await?;
        Ok((scratch, kit))
    }

    /// TMDB's answer for a title without a TVDB id.
    fn on_tmdb(kind: &str, id: i64) {
        crate::tmdb::remember_title_for_tests(
            kind,
            id,
            "en",
            json!({
                "id": id, "title": "T", "name": "T", "genres": [], "original_language": "en",
                "keywords": {"keywords": [], "results": []}, "external_ids": {"tvdb_id": null},
            }),
        );
    }

    #[tokio::test]
    async fn an_open_request_behind_a_finished_one_is_a_duplicate() -> anyhow::Result<()> {
        let (scratch, kit) = kit_with("create-duplicate", json!({})).await?;
        let db = &scratch.db;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (1, 'movie', 9300001, 2)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById") VALUES (1, 5, 'movie', 1, 2)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById") VALUES (2, 1, 'movie', 1, 2)"#,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (2, 'tv', 9300002, 2)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById") VALUES (3, 1, 'tv', 2, 2)"#,
                r#"INSERT INTO "season_request" ("seasonNumber", "status", "requestId") VALUES (1, 1, 3)"#,
            ],
        )
        .await?;
        on_tmdb("movie", 9_300_001);
        on_tmdb("tv", 9_300_002);
        let movie = json!({"mediaType": "movie", "mediaId": 9_300_001, "is4k": false});
        assert_eq!(post(&kit, PLAIN, movie).await?.0, 409, "the newer one");
        let unsaid = json!({"mediaType": "movie", "mediaId": 9_300_001});
        assert_eq!(post(&kit, PLAIN, unsaid).await?.0, 409, "without is4k");
        let season = json!({"mediaType": "tv", "mediaId": 9_300_002, "seasons": [1]});
        assert_eq!(
            post(&kit, PLAIN, season).await?.0,
            202,
            "a requested season without is4k"
        );
        scratch::run(
            db,
            &[r#"UPDATE "media_request" SET "status" = 3 WHERE "id" = 2"#],
        )
        .await?;
        let again = json!({"mediaType": "movie", "mediaId": 9_300_001});
        assert_eq!(post(&kit, PLAIN, again).await?.0, 201, "none is open");
        Ok(())
    }

    #[tokio::test]
    async fn the_picked_series_is_kept_on_a_known_title() -> anyhow::Result<()> {
        let (scratch, kit) = kit_with("create-tvdb", json!({})).await?;
        let db = &scratch.db;
        // Titles known from a watchlist, and another show with TVDB id 71.
        scratch::run(
            db,
            &[
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (1, 'tv', 9300011, 1)"#,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (2, 'tv', 9300012, 1)"#,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "tvdbId", "status") VALUES (3, 'tv', 9300013, 71, 5)"#,
            ],
        )
        .await?;
        for (tmdb_id, picked) in [(9_300_011, 70), (9_300_012, 71), (9_300_013, 72)] {
            on_tmdb("tv", tmdb_id);
            let body =
                json!({"mediaType": "tv", "mediaId": tmdb_id, "tvdbId": picked, "seasons": [1]});
            let (status, answer) = post(&kit, PLAIN, body).await?;
            assert_eq!(status, 201, "requested: {answer}");
            if picked == 70 {
                assert_eq!(
                    answer.pointer("/media/tvdbId"),
                    Some(&json!(70)),
                    "in the answer"
                );
            }
        }
        assert_eq!(
            ints(
                db,
                r#"SELECT COALESCE("tvdbId", 0) FROM "media" ORDER BY "id""#
            )
            .await?,
            [70, 0, 71],
            "saved, left out as another show has it, and never replaced"
        );
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media" ORDER BY "id""#).await?,
            [M_PENDING, M_PENDING, M_AVAILABLE],
            "with the statuses"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_hanging_radarr_holds_up_only_its_own_request() -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let (_scratch, kit) = kit_with(
            "create-hanging",
            json!({"radarr": [{
                "id": 0, "name": "Radarr", "hostname": "127.0.0.1", "port": port, "apiKey": "k",
                "isDefault": true, "is4k": false, "tagRequests": true,
            }]}),
        )
        .await?;
        on_tmdb("movie", 9_300_021);
        on_tmdb("movie", 9_300_022);
        let slow = post(
            &kit,
            AUTO_APPROVED,
            json!({"mediaType": "movie", "mediaId": 9_300_021}),
        );
        tokio::pin!(slow);
        // Radarr takes the connection and never answers.
        let _connection = tokio::select! {
            answer = &mut slow => anyhow::bail!("answered without Radarr: {answer:?}"),
            connection = listener.accept() => connection?,
        };
        let quick = post(
            &kit,
            PLAIN,
            json!({"mediaType": "movie", "mediaId": 9_300_022}),
        );
        let (status, _) = tokio::time::timeout(PATIENCE, quick).await??;
        assert_eq!(status, 201, "another user's request goes through");
        Ok(())
    }

    #[tokio::test]
    async fn the_title_is_looked_up_before_the_lock() -> anyhow::Result<()> {
        let (_scratch, kit) = kit_with("create-lookup", json!({})).await?;
        on_tmdb("tv", 9_300_031);
        let _held = REQUEST_LOCK.lock().await;
        let body = json!({
            "mediaType": "tv", "mediaId": 9_300_031,
            "episodeSelection": {"type": "single", "episodeTvdbId": 1},
        });
        let (status, _) = tokio::time::timeout(PATIENCE, post(&kit, PLAIN, body)).await??;
        assert_eq!(status, 409, "TMDB's answer is judged while others request");
        Ok(())
    }

    #[tokio::test]
    async fn requests_at_once_share_neither_title_nor_quota() -> anyhow::Result<()> {
        let (scratch, kit) = kit_with("create-race", json!({})).await?;
        for id in [9_300_041, 9_300_042, 9_300_043] {
            on_tmdb("movie", id);
        }
        let movie = |id: i64| json!({"mediaType": "movie", "mediaId": id, "is4k": false});
        let (one, two) = tokio::join!(
            post(&kit, AUTO_APPROVED, movie(9_300_041)),
            post(&kit, PLAIN, movie(9_300_041)),
        );
        let mut statuses = [one?.0, two?.0];
        statuses.sort_unstable();
        assert_eq!(statuses, [201, 409], "one title");
        let (one, two) = tokio::join!(
            post(&kit, ONE_MOVIE, movie(9_300_042)),
            post(&kit, ONE_MOVIE, movie(9_300_043)),
        );
        let mut statuses = [one?.0, two?.0];
        statuses.sort_unstable();
        assert_eq!(statuses, [201, 403], "a quota of one");
        assert_eq!(
            ints(&scratch.db, r#"SELECT COUNT(*) FROM "media_request""#).await?,
            [2],
            "one request each"
        );
        Ok(())
    }

    /// A Sonarr that knows series 7 and holds the first request for
    /// `hangs` back: its port, that request's connection, the paths asked
    /// for and whether it answers everything with a 500.
    async fn slow_sonarr(hangs: &'static str) -> anyhow::Result<SlowSonarr> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let (hand_over, held) = tokio::sync::oneshot::channel();
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let broken = Arc::new(AtomicBool::new(false));
        let (log, is_broken) = (Arc::clone(&asked), Arc::clone(&broken));
        tokio::spawn(async move {
            let mut hand_over = Some(hand_over);
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0_u8; 4096];
                let read = stream.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(buf.get(..read).unwrap_or_default());
                let target = request.split(' ').nth(1).unwrap_or_default();
                let path = target.split('?').next().unwrap_or_default();
                let path = path.trim_start_matches("/api/v3").to_owned();
                crate::sync::lock(&log).push(path.clone());
                if path == hangs {
                    if let Some(hand_over) = hand_over.take() {
                        hand_over.send(stream).ok();
                        continue;
                    }
                }
                let body = match path.as_str() {
                    "/api" => json!({"current": "v3"}),
                    "/tag" => json!([{"id": 9, "label": "2-two"}]),
                    "/series/lookup" => json!([{"id": 7, "tvdbId": 9400}]),
                    "/episode" => json!([
                        {"id": 1, "tvdbId": 9401, "seasonNumber": 1, "monitored": true},
                        {"id": 2, "tvdbId": 9402, "seasonNumber": 1, "monitored": true},
                    ]),
                    _ => json!({"id": 7, "tvdbId": 9400, "titleSlug": "t", "seasons": []}),
                };
                let status = if is_broken.load(Ordering::SeqCst) {
                    500
                } else {
                    200
                };
                reply(&mut stream, status, &body).await;
            }
        });
        Ok(SlowSonarr {
            port,
            held,
            asked,
            broken,
        })
    }

    struct SlowSonarr {
        port: u16,
        held: tokio::sync::oneshot::Receiver<TcpStream>,
        asked: Arc<Mutex<Vec<String>>>,
        broken: Arc<AtomicBool>,
    }

    async fn reply(stream: &mut TcpStream, status: u16, body: &Value) {
        let body = body.to_string();
        let answer = format!(
            "HTTP/1.1 {status} S\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(answer.as_bytes()).await.ok();
    }

    /// Waits until the only value `sql` reads is `wanted`.
    async fn becomes(db: &crate::db::Db, sql: &str, wanted: i64) -> anyhow::Result<()> {
        let reached = async {
            while ints(db, sql).await? != [wanted] {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            anyhow::Ok(())
        };
        tokio::time::timeout(PATIENCE, reached)
            .await
            .with_context(|| format!("{sql} never gave {wanted}"))?
    }

    #[tokio::test]
    async fn a_slow_send_leaves_the_newer_selection_alone() -> anyhow::Result<()> {
        const STATUS: &str = r#"SELECT "status" FROM "media_request""#;
        const SENT: &str = r#"SELECT COALESCE("externalServiceId", 0) FROM "media""#;
        for language in ["en", "eng"] {
            crate::tmdb::remember_title_for_tests(
                "tv",
                9_300_051,
                language,
                json!({
                    "id": 9_300_051, "name": "T", "genres": [], "original_language": "en",
                    "keywords": {"results": []}, "external_ids": {"tvdb_id": 9400},
                }),
            );
        }
        crate::tvdb::remember_for_tests(
            "/series/9400/extended?meta=episodes&short=true",
            json!({"data": {"seasons": [{"number": 1, "type": {"type": "official"}}]}}),
        );
        crate::tvdb::remember_for_tests(
            "/series/9400/episodes/default/eng?page=0",
            json!({"data": {"episodes": [
                {"id": 9401, "seasonNumber": 1, "number": 1, "name": "One", "aired": "2020-01-01"},
                {"id": 9402, "seasonNumber": 1, "number": 2, "name": "Two", "aired": "2020-01-08"},
            ]}}),
        );
        let after = |id: i64| {
            json!({
                "mediaType": "tv", "mediaId": 9_300_051,
                "episodeSelection": {"type": "after", "startEpisodeTvdbId": id},
            })
        };
        // Before the add, in it, and before it with a late answer.
        for (hangs, late) in [("/tag", 500), ("/series/lookup", 500), ("/tag", 200)] {
            let sonarr = slow_sonarr(hangs).await?;
            let (scratch, kit) = kit_with(
                "create-superseded",
                json!({
                    "main": {"partialRequestsEnabled": true},
                    "metadataSettings": {"tv": "tvdb", "anime": "tvdb"},
                    "sonarr": [{
                        "id": 0, "name": "Sonarr", "hostname": "127.0.0.1", "port": sonarr.port,
                        "apiKey": "k", "isDefault": true, "is4k": false, "tagRequests": true,
                        "preventSearch": true,
                    }],
                }),
            )
            .await?;
            let db = &scratch.db;
            let kit = Arc::new(kit);
            let older = tokio::spawn({
                let (kit, body) = (Arc::clone(&kit), after(9401));
                async move { post(&kit, AUTO_APPROVED, body).await }
            });
            let mut held = tokio::time::timeout(PATIENCE, sonarr.held).await??;
            let newer = post(&kit, AUTO_APPROVED, after(9402));
            let (status, answer) = tokio::time::timeout(PATIENCE, newer).await??;
            assert_eq!(status, 201, "replaced: {answer}");
            if hangs == "/tag" {
                becomes(db, SENT, 7).await?;
            } else {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                assert_eq!(ints(db, SENT).await?, [0], "it waits its turn");
            }
            reply(&mut held, late, &json!([{"id": 9, "label": "2-two"}])).await;
            drop(held);
            assert_eq!(older.await??.0, 201, "the older one is answered");
            becomes(db, SENT, 7).await?;
            // Time for a wrong send or status to show.
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            assert_eq!(
                ints(db, STATUS).await?,
                [APPROVED],
                "{hangs} answering {late} says nothing about the newer one"
            );
            let lookups = crate::sync::lock(&sonarr.asked)
                .iter()
                .filter(|path| *path == "/series/lookup")
                .count();
            let wanted = if hangs == "/tag" { 1 } else { 2 };
            assert_eq!(lookups, wanted, "the older one isn't sent after the newer");

            sonarr.broken.store(true, Ordering::SeqCst);
            assert_eq!(post(&kit, AUTO_APPROVED, after(9401)).await?.0, 201);
            becomes(db, STATUS, crate::lifecycle::FAILED).await?;
        }
        Ok(())
    }

    #[test]
    fn a_service_request_is_never_a_4k_one() -> Result<(), String> {
        let body = routed_body(&json!({
            "mediaType": "movie", "mediaId": 5, "is4k": true, "isServiceRequest": true, "serverId": 1
        }))?;
        assert_eq!(body.slot(), Slot::Service(1), "its server alone counts");
        assert!(!body.is4k, "stored as not 4K");
        let silent = routed_body(&json!({
            "mediaType": "movie", "mediaId": 5, "isServiceRequest": true, "serverId": 1
        }))?;
        assert_eq!(silent.slot(), Slot::Service(1), "leaving is4k out");
        let standard = routed_body(&json!({
            "mediaType": "movie", "mediaId": 5, "is4k": true, "isServiceRequest": false, "serverId": 1
        }))?;
        assert_eq!(standard.slot(), Slot::Uhd, "false is an ordinary request");
        Ok(())
    }

    #[test]
    fn a_service_request_leaves_the_media_statuses() -> Result<(), String> {
        let service = routed_body(&json!({
            "mediaType": "movie", "mediaId": 5, "isServiceRequest": true, "serverId": 1
        }))?;
        let standard = routed_body(&json!({"mediaType": "movie", "mediaId": 5}))?;
        let status = |existing: Option<i64>, body: &Body| {
            let media = existing.map(|status| MediaRow {
                status,
                status4k: status,
                ..MediaRow::default()
            });
            media_plan(media, body, &json!({"id": 5})).map(|plan| plan.status)
        };
        assert_eq!(status(None, &service), Ok((M_UNKNOWN, M_UNKNOWN)), "new");
        assert_eq!(
            status(None, &standard),
            Ok((M_PENDING, M_UNKNOWN)),
            "unlike an ordinary request"
        );
        for known in [M_UNKNOWN, M_PENDING, M_PROCESSING, M_AVAILABLE, M_DELETED] {
            assert_eq!(status(Some(known), &service), Ok((known, known)), "{known}");
        }
        assert!(
            status(Some(M_BLOCKLISTED), &service).is_err(),
            "blocklisted"
        );
        Ok(())
    }

    pub(super) const PLAIN: (i64, i64) = (3, REQUEST);
    pub(super) const ADVANCED: (i64, i64) = (2, REQUEST | REQUEST_ADVANCED);
    pub(super) const MOVIE: i64 = 9_200_001;
    pub(super) const NEW_MOVIE: i64 = 9_200_002;
    pub(super) const SHOW: i64 = 9_200_003;

    /// Server 1 is labelled; 0 is the default and 2 another ordinary one.
    pub(super) fn servers() -> Value {
        let list = json!([
            {"id": 0, "name": "Main", "is4k": false, "isDefault": true, "activeProfileId": 10, "activeDirectory": "/main"},
            {"id": 1, "name": "Second", "is4k": false, "isDefault": false, "syncEnabled": true, "buttonLabel": "Dub", "activeProfileId": 11, "activeDirectory": "/dub", "tags": [5]},
            {"id": 2, "name": "Third", "is4k": false, "isDefault": false, "activeProfileId": 12, "activeDirectory": "/third"}
        ]);
        json!({"radarr": list, "sonarr": list})
    }

    /// Two users, a movie available as the original and a series with
    /// season 1 of it, season 2 on server 1.
    pub(super) async fn kit(tag: &str) -> anyhow::Result<(scratch::Scratch, Kit)> {
        let scratch = scratch::sqlite(tag).await?;
        scratch::run(
            &scratch.db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (1, 'admin@example.test', '', 2), (2, 'advanced@example.test', '', 8224), (3, 'plain@example.test', '', 32)"#,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "updatedAt") VALUES (1, 'movie', 9200001, 5, '2020-01-01 00:00:00'), (2, 'tv', 9200003, 4, '2020-01-01 00:00:00')"#,
                r#"INSERT INTO "season" ("seasonNumber", "status", "mediaId") VALUES (1, 5, 2), (2, 1, 2)"#,
                r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status", "seasonStatuses") VALUES (2, 1, 4, '{"2":5}')"#,
            ],
        )
        .await?;
        let kit = Kit::new(tag, scratch.db.clone(), servers())?;
        kit.state
            .settings
            .update(|doc| crate::settings::merge(doc, servers()))
            .await?;
        for id in [MOVIE, NEW_MOVIE] {
            let movie = json!({"id": id, "title": "M", "genres": [], "original_language": "en", "keywords": {"keywords": []}});
            crate::tmdb::remember_title_for_tests("movie", id, "en", movie);
        }
        let show = json!({"id": SHOW, "name": "S", "genres": [], "original_language": "en", "keywords": {"results": []}, "seasons": []});
        crate::tmdb::remember_title_for_tests("tv", SHOW, "en", show);
        Ok((scratch, kit))
    }

    pub(super) async fn post(
        kit: &Kit,
        user: (i64, i64),
        body: Value,
    ) -> anyhow::Result<(u16, Value)> {
        kit.call(
            create,
            (Method::POST, "/api/v1/request"),
            Some(user),
            Some(body),
        )
        .await
    }

    /// The statuses of what was sent, for the keys that matter here.
    pub(super) fn answered(answer: &Value, keys: &[&str]) -> Vec<Value> {
        keys.iter()
            .map(|key| answer.get(*key).cloned().unwrap_or_else(|| json!("absent")))
            .collect()
    }

    #[tokio::test]
    async fn an_advanced_requester_may_name_a_labelled_server() -> anyhow::Result<()> {
        let (scratch, kit) = kit("reqcreate-service").await?;
        let db = &scratch.db;
        let media = r#"SELECT * FROM "media""#;
        let before = db.rows(media, &[]).await?;
        let ask = json!({
            "mediaType": "movie", "mediaId": MOVIE, "is4k": false, "isServiceRequest": true,
            "serverId": 1, "profileId": 9, "rootFolder": "/x", "tags": [7]
        });
        let (status, answer) = post(&kit, ADVANCED, ask.clone()).await?;
        assert_eq!(status, 201, "made: {answer}");
        assert_eq!(
            answered(
                &answer,
                &[
                    "status",
                    "is4k",
                    "isServiceRequest",
                    "serverId",
                    "profileId",
                    "rootFolder",
                    "tags"
                ]
            ),
            [
                json!(PENDING),
                json!(false),
                json!(true),
                json!(1),
                json!(9),
                json!("/x"),
                json!([7])
            ],
            "for that server, with the options picked for it"
        );
        let row = db.request_by_id(1).await?;
        assert_eq!(
            row.map(|r| (r.slot(), r.profile_id, r.is4k)),
            Some((Slot::Service(1), Some(9), false)),
            "and stored so"
        );
        assert_eq!(db.rows(media, &[]).await?, before, "media is untouched");
        assert_eq!(post(&kit, ADVANCED, ask.clone()).await?.0, 409, "asked for");

        // The original can still be requested, by a user who can't send it
        // elsewhere: `serverId` is ignored without the permission.
        let standard =
            json!({"mediaType": "movie", "mediaId": MOVIE, "is4k": false, "serverId": 1});
        let (status, answer) = post(&kit, PLAIN, standard.clone()).await?;
        assert_eq!(status, 201, "beside it: {answer}");
        assert_eq!(
            answered(&answer, &["isServiceRequest", "serverId"]),
            [json!("absent"), Value::Null],
            "an ordinary request for the default server"
        );
        assert_eq!(
            post(&kit, PLAIN, ask.clone()).await?.0,
            409,
            "so is `isServiceRequest`: this asks for the original again"
        );

        // Request 1 completes, a second one opens behind it.
        scratch::run(db, &[r#"UPDATE "media_request" SET "status" = 5"#]).await?;
        assert_eq!(post(&kit, ADVANCED, ask.clone()).await?.0, 201, "once more");
        assert_eq!(
            post(&kit, ADVANCED, ask.clone()).await?.0,
            409,
            "still open"
        );
        // A failed one can be retried, so it is open too.
        scratch::run(
            db,
            &[r#"UPDATE "media_request" SET "status" = 4 WHERE "id" = 3"#],
        )
        .await?;
        assert_eq!(post(&kit, ADVANCED, ask).await?.0, 409, "failed");
        Ok(())
    }

    #[tokio::test]
    async fn requests_name_a_server_of_their_own_copy() -> anyhow::Result<()> {
        let (scratch, kit) = kit("reqcreate-server").await?;
        let body = |extra: Value| {
            let mut body = json!({"mediaType": "movie", "mediaId": NEW_MOVIE});
            crate::settings::merge(&mut body, extra);
            body
        };
        for extra in [
            json!({"isServiceRequest": true}),
            json!({"isServiceRequest": true, "serverId": -1}),
            json!({"isServiceRequest": true, "serverId": 0}),
            json!({"isServiceRequest": true, "serverId": 2}),
            json!({"isServiceRequest": true, "serverId": 9}),
        ] {
            let (status, answer) = post(&kit, ADVANCED, body(extra.clone())).await?;
            assert_eq!(status, 400, "{extra}: {answer}");
        }
        let (status, answer) = post(&kit, ADVANCED, body(json!({"serverId": 1}))).await?;
        assert_eq!(status, 400, "an ordinary request for the dub: {answer}");
        let requests = r#"SELECT "id" FROM "media_request""#;
        assert!(ints(&scratch.db, requests).await?.is_empty(), "none made");
        let media = r#"SELECT "id" FROM "media" WHERE "tmdbId" = 9200002"#;
        assert!(ints(&scratch.db, media).await?.is_empty(), "nor its media");

        let advanced =
            json!({"isServiceRequest": true, "serverId": 1, "profileId": 9, "tags": [7]});
        let (status, answer) = post(&kit, ADVANCED, body(advanced)).await?;
        assert_eq!(status, 201, "{answer}");
        assert_eq!(
            answered(&answer, &["serverId", "profileId", "tags"]),
            [json!(1), json!(9), json!([7])],
            "an advanced requester's choices are kept"
        );
        let statuses = r#"SELECT "status" * 10 + "status4k" FROM "media" WHERE "tmdbId" = 9200002"#;
        assert_eq!(
            ints(&scratch.db, statuses).await?,
            [M_UNKNOWN * 11],
            "a new title is unknown to the default servers"
        );
        let (status, _) = post(&kit, ADVANCED, body(json!({"serverId": 2}))).await?;
        assert_eq!(status, 201, "another ordinary server");

        // Deleted while the request waited: only the latest settings know.
        kit.state
            .settings
            .update(|doc| {
                if let Some(doc) = doc.as_object_mut() {
                    doc.insert(String::from("radarr"), json!([]));
                }
            })
            .await?;
        let late = json!({"mediaType": "movie", "mediaId": MOVIE, "isServiceRequest": true, "serverId": 1});
        assert_eq!(post(&kit, ADVANCED, late).await?.0, 400, "gone by now");
        Ok(())
    }

    #[tokio::test]
    async fn a_labelled_sonarr_takes_whole_seasons_it_lacks() -> anyhow::Result<()> {
        let (scratch, kit) = kit("reqcreate-seasons").await?;
        let db = &scratch.db;
        let ask = |extra: Value| {
            let mut body = json!({"mediaType": "tv", "mediaId": SHOW, "isServiceRequest": true, "serverId": 1});
            crate::settings::merge(&mut body, extra);
            body
        };
        let one = json!({"episodeSelection": {"type": "single", "episodeTvdbId": 1}});
        assert_eq!(post(&kit, ADVANCED, ask(one)).await?.0, 400, "an episode");

        let (status, answer) = post(&kit, ADVANCED, ask(json!({"seasons": [1, 2]}))).await?;
        assert_eq!(status, 201, "{answer}");
        assert_eq!(
            answered(
                &answer,
                &[
                    "serverId",
                    "profileId",
                    "rootFolder",
                    "tags",
                    "tvQuotaUnits"
                ]
            ),
            [json!(1), json!(11), json!("/dub"), json!([5]), json!(1)],
            "with that server's own defaults"
        );
        let seasons = r#"SELECT "seasonNumber" FROM "season_request""#;
        assert_eq!(
            ints(db, seasons).await?,
            [1],
            "season 1 is there as the original only, season 2 on the server"
        );
        let again = post(&kit, ADVANCED, ask(json!({"seasons": [1, 2]}))).await?;
        assert_eq!(again.0, 202, "nothing left there");
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "season" ORDER BY "id""#).await?,
            [M_AVAILABLE, M_UNKNOWN],
            "the original's seasons are untouched"
        );
        let standard =
            json!({"mediaType": "tv", "mediaId": SHOW, "is4k": false, "seasons": [1, 2]});
        let (status, answer) = post(&kit, PLAIN, standard).await?;
        assert_eq!(status, 201, "{answer}");
        assert_eq!(
            ints(
                db,
                r#"SELECT "seasonNumber" FROM "season_request" WHERE "requestId" = 2"#
            )
            .await?,
            [2],
            "the original still lacks season 2"
        );
        Ok(())
    }

    #[tokio::test]
    async fn service_requests_use_up_the_quota() -> anyhow::Result<()> {
        let (scratch, kit) = kit("reqcreate-quota").await?;
        scratch::run(
            &scratch.db,
            &[r#"UPDATE "user" SET "movieQuotaLimit" = 1, "movieQuotaDays" = 7, "requestTargets" = '{"movie":[1],"tv":null}' WHERE "id" = 3"#],
        )
        .await?;
        let ask = |id: i64| json!({"mediaType": "movie", "mediaId": id});
        assert_eq!(post(&kit, PLAIN, ask(MOVIE)).await?.0, 201, "the first");
        assert_eq!(post(&kit, PLAIN, ask(NEW_MOVIE)).await?.0, 403, "spent");
        Ok(())
    }

    #[test]
    fn each_copy_covers_its_own_seasons() {
        use crate::db::{SeasonRequestRow, SeasonRow};
        use crate::serviceslot::ServiceStatusRow;

        let media = MediaRow {
            seasons: vec![SeasonRow {
                season_number: 1,
                status: M_AVAILABLE,
                status4k: M_UNKNOWN,
                ..SeasonRow::default()
            }],
            services: vec![ServiceStatusRow {
                service_id: 1,
                season_statuses: std::collections::BTreeMap::from([(2, M_AVAILABLE)]),
                ..ServiceStatusRow::default()
            }],
            ..MediaRow::default()
        };
        let request = |is_service_request: bool, season: i64| RequestRow {
            status: PENDING,
            is_service_request,
            server_id: Some(1),
            seasons: vec![SeasonRequestRow {
                season_number: season,
                ..SeasonRequestRow::default()
            }],
            ..RequestRow::default()
        };
        let requests = [request(false, 3), request(true, 4)];
        let left = |slot| plan_seasons(&[1, 2, 3, 4], Some(&media), &requests, slot);
        assert_eq!(
            left(Slot::Standard),
            [2, 4],
            "season 1 is there, 3 asked for"
        );
        assert_eq!(left(Slot::Uhd), [1, 2, 3, 4], "nothing in 4K");
        assert_eq!(
            left(Slot::Service(1)),
            [1, 3],
            "server 1 has season 2, and 4 is asked for there"
        );
        assert_eq!(left(Slot::Service(2)), [1, 2, 3, 4], "another server");
        let active = |slot| episodeselect::active(&requests, slot).len();
        assert_eq!(
            [
                active(Slot::Standard),
                active(Slot::Uhd),
                active(Slot::Service(1))
            ],
            [1, 0, 1],
            "one open request each"
        );
    }
}
