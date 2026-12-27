//! `POST /user/{id}/settings/*` from `server/routes/user/usersettings.ts`:
//! main, password, permissions, notifications and discover.

use std::future::Future;
use std::pin::Pin;

use axum::http::Method;
use serde_json::{Map, Value};

use super::draft::fail_on_err;
use super::userwrite::{
    body_object, can_make_permissions_change, can_modify_user, check_fields, flag, has_permission,
    int, load_user, may_modify, own_or_admin, text, Kind, ADMIN, MANAGE_USERS, USER_TYPE_PLEX,
};
use super::{Outcome, Ready, Table};
use crate::auth::CurrentUser;
use crate::db::{Bind, Db, UserRecord, UserSettingsRecord};
use crate::dbtx::{self, Exec};
use crate::jobs::syncutil::Tx;
use crate::libraryversions::play_version;
use crate::requesttargets;
use crate::typeorm::{self, Changes};

type Native<'a> = Pin<Box<dyn Future<Output = Outcome> + Send + 'a>>;

/// This module's routes.
pub(super) const ROUTES: &Table = &[
    ("/api/v1/user/{id}/settings/main", Method::POST, main),
    (
        "/api/v1/user/{id}/settings/password",
        Method::POST,
        password,
    ),
    (
        "/api/v1/user/{id}/settings/permissions",
        Method::POST,
        permissions,
    ),
    (
        "/api/v1/user/{id}/settings/notifications",
        Method::POST,
        notifications,
    ),
    (
        "/api/v1/user/{id}/settings/discover",
        Method::POST,
        discover,
    ),
];

macro_rules! try_forward {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(why) => return Outcome::forward(why),
        }
    };
}

macro_rules! try_db {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => return Outcome::forward(format!("database: {e:#}")),
        }
    };
}

/// The owner's settings are the owner's alone.
const OWNER_ONLY: &str = "You do not have permission to modify this user's settings.";

/// `DEFAULT_SKIPPED_EPISODE_PROGRESS_THRESHOLD` and its range.
const SKIPPED_THRESHOLD: (i64, i64, i64) = (50, 1, 100);
/// `DEFAULT_WATCH_AHEAD_EPISODE_COUNT` and its range.
const WATCH_AHEAD: (i64, i64, i64) = (10, 1, 50);

/// `skippedEpisodeProgressThreshold` / `watchAheadEpisodeCount` for a whole
/// number (or nothing).
fn clamped(value: Option<i64>, (default, min, max): (i64, i64, i64)) -> Value {
    Value::from(value.map_or(default, |v| v.clamp(min, max)))
}

/// A body field put back into the response the way `save()` leaves the
/// entity: the value when assigned, `null` for an `undefined` nullable
/// column of an entity that was written, nothing otherwise.
fn echoed(out: &mut Map<String, Value>, key: &str, assigned: Option<&Value>, written: bool) {
    match assigned {
        Some(v) => {
            out.insert(String::from(key), v.clone());
        }
        None if written => {
            out.insert(String::from(key), Value::Null);
        }
        None => {}
    }
}

/// What `userRepository.save(user)` cascades to the user's settings.
enum Cascade<'a> {
    /// Nothing.
    Nothing,
    /// An update of the row with this id.
    Update(i64, &'a Changes),
    /// A new row with these columns.
    Insert(&'a [(&'a str, Value)]),
}

/// Run a user update (with `updatedAt`) and the settings write it
/// cascades to, in one transaction as the save runs them.
async fn save(db: &Db, user_id: i64, user: &Changes, settings: Cascade<'_>) -> anyhow::Result<()> {
    let mut tx = Tx::begin(db).await?;
    let exec = &mut Exec::Tx(&mut tx);
    dbtx::run(exec, user.update_sql("user", user_id, true)?).await?;
    match settings {
        Cascade::Nothing => {}
        Cascade::Update(id, changes) => {
            dbtx::run(exec, changes.update_sql("user_settings", id, false)?).await?;
        }
        Cascade::Insert(columns) => {
            dbtx::insert(exec, "user_settings", columns).await?;
        }
    }
    tx.commit().await
}

// ---------------------------------------------------------------------------
// POST /settings/main
// ---------------------------------------------------------------------------

/// The per-user quota fields of `/settings/main`, which the handler only
/// assigns when a manager edits someone without `MANAGE_USERS`.
const QUOTA_FIELDS: [(&str, &[Kind]); 4] = [
    ("movieQuotaLimit", &[Kind::Int, Kind::Null]),
    ("movieQuotaDays", &[Kind::Int, Kind::Null]),
    ("tvQuotaLimit", &[Kind::Int, Kind::Null]),
    ("tvQuotaDays", &[Kind::Int, Kind::Null]),
];

const MAIN_FIELDS: [(&str, &[Kind]); 17] = [
    ("username", &[Kind::Text, Kind::Null]),
    ("email", &[Kind::Text]),
    // `locale` is nullable in the schema, but the column is NOT NULL: a
    // null fails the save (see `main`).
    ("locale", &[Kind::Text, Kind::Null]),
    ("discoverRegion", &[Kind::Text, Kind::Null]),
    ("streamingRegion", &[Kind::Text, Kind::Null]),
    ("originalLanguage", &[Kind::Text, Kind::Null]),
    ("globalMovieQuotaDays", &[Kind::Number, Kind::Null]),
    ("globalMovieQuotaLimit", &[Kind::Number, Kind::Null]),
    ("globalTvQuotaLimit", &[Kind::Number, Kind::Null]),
    ("globalTvQuotaDays", &[Kind::Number, Kind::Null]),
    ("watchlistSyncMovies", &[Kind::Bool, Kind::Null]),
    ("watchlistSyncTv", &[Kind::Bool, Kind::Null]),
    (
        "autoCompleteSkippedEpisodeEndings",
        &[Kind::Bool, Kind::Null],
    ),
    (
        "autoCompleteSkippedEpisodeThreshold",
        &[Kind::Int, Kind::Null],
    ),
    ("watchAheadEpisodeCount", &[Kind::Int, Kind::Null]),
    ("showAdultContent", &[Kind::Bool, Kind::Null]),
    ("playVersion", &[Kind::Text, Kind::Null]),
];

/// The integer settings, validated to their schema ranges; `None` means
/// the handler leaves the column alone.
fn ranged(
    body: &Map<String, Value>,
    key: &str,
    (_, min, max): (i64, i64, i64),
) -> Result<Option<i64>, String> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_i64() {
            Some(n) if (min..=max).contains(&n) => Ok(Some(n)),
            _ => Err(format!("{key} outside what the validator accepts")),
        },
    }
}

/// `POST /user/{id}/settings/main`.
fn main<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.no_query());
        let id = try_forward!(super::params::path_int(ctx, 2));
        let viewer = try_forward!(own_or_admin(ctx, id));
        let body = try_forward!(body_object(ctx));
        try_forward!(check_fields(body, &MAIN_FIELDS));
        let threshold = try_forward!(ranged(
            body,
            "autoCompleteSkippedEpisodeThreshold",
            SKIPPED_THRESHOLD
        ));
        let watch_ahead = try_forward!(ranged(body, "watchAheadEpisodeCount", WATCH_AHEAD));
        // The two target lists share one column. Serialize the read, merge
        // and save with other target edits and server retirement.
        let targets_guard = if body.contains_key("requestTargets") {
            Some(super::requestcreate::REQUEST_LOCK.lock().await)
        } else {
            None
        };
        let latest;
        let ctx = if targets_guard.is_some() {
            let settings = match ctx.state.settings.current().await {
                Ok(settings) => settings,
                Err(err) => return Outcome::forward(format!("reading servers: {err:#}")),
            };
            latest = Ready {
                settings,
                ..ctx.clone()
            };
            &latest
        } else {
            ctx
        };
        let (user, settings) = match try_forward!(load_user(ctx, id).await) {
            Ok(loaded) => loaded,
            Err(outcome) => return outcome,
        };
        if (user.id == 1 && viewer.id != 1) || !can_modify_user(user.id, user.permissions, viewer) {
            return ctx.error(403, OWNER_ONLY);
        }
        if !has_permission(user.permissions, MANAGE_USERS) && viewer.id != user.id {
            try_forward!(check_fields(body, &QUOTA_FIELDS));
        }
        let request_targets = match request_targets(ctx, body, &user, viewer) {
            Ok(targets) => targets,
            Err(answer) => return *answer,
        };
        let _labels = if body.contains_key("playVersion") {
            match super::arrsettings::label_guard(ctx).await {
                Ok(guard) => Some(guard),
                Err(outcome) => return outcome,
            }
        } else {
            None
        };
        let Ok(play_version) = sent_play_version(ctx, body).await else {
            return ctx.error(400, "No server has that version name.");
        };
        let old_email = user.email.as_deref().unwrap_or("").to_lowercase();
        let email = if user.user_type == USER_TYPE_PLEX {
            old_email.clone()
        } else {
            body.get("email")
                .and_then(Value::as_str)
                .filter(|e| !e.is_empty())
                .or_else(|| user.jellyfin_username.as_deref().filter(|n| !n.is_empty()))
                .map_or_else(|| old_email.clone(), str::to_owned)
        };
        if old_email != email {
            let taken = try_db!(
                ctx.state
                    .db
                    .scalar(
                        r#"SELECT COUNT(*) FROM "user" WHERE "email" = ?1 AND "id" != ?2"#,
                        &[Bind::Text(email.to_lowercase()), Bind::Int(user.id)],
                    )
                    .await
            );
            if taken > 0 {
                return ctx.error(400, "INVALID_EMAIL");
            }
        }
        if body.get("locale").is_some_and(Value::is_null) {
            // The column is NOT NULL; the save fails.
            return ctx.error(500, "locale must not be null.");
        }
        let mut user_changes = main_user_changes(body, &user, viewer.id, &email);
        let stored_targets = text(user.request_targets.as_ref());
        user_changes.assign(
            "requestTargets",
            Some(&text(request_targets.as_ref())),
            &stored_targets,
        );
        let settings_out = if let Some(s) = settings.as_ref() {
            let mut changes = main_settings_changes(body, s, threshold, watch_ahead);
            changes.assign(
                "playVersion",
                play_version.as_ref(),
                &text(s.play_version.as_ref()),
            );
            let written = changes.any() || typeorm::settings_change_by_itself(s);
            let saved = save(
                &ctx.state.db,
                user.id,
                &user_changes,
                Cascade::Update(s.id, &changes),
            )
            .await;
            if let Err(e) = saved {
                tracing::error!("saving the settings of user {} failed: {e:#}", user.id);
                return ctx.error(500, &crate::db::failure_message(&e));
            }
            main_settings_json(body, Some(s), written, threshold, watch_ahead)
        } else {
            let mut columns = main_settings_columns(user.id, body, threshold, watch_ahead);
            columns.extend(play_version.clone().map(|name| ("playVersion", name)));
            let saved = save(
                &ctx.state.db,
                user.id,
                &user_changes,
                Cascade::Insert(&columns),
            )
            .await;
            if let Err(e) = saved {
                tracing::error!("saving the settings of user {} failed: {e:#}", user.id);
                return ctx.error(500, &crate::db::failure_message(&e));
            }
            main_settings_json(body, None, true, threshold, watch_ahead)
        };
        let mut out = Map::new();
        echoed(
            &mut out,
            "username",
            body.get("username"),
            user_changes.any(),
        );
        out.extend(settings_out);
        out.insert(String::from("email"), Value::from(email));
        let plays_first = play_version
            .unwrap_or_else(|| text(settings.as_ref().and_then(|s| s.play_version.as_ref())));
        if let Some(name) =
            super::usersettings::play_version_json(&ctx.settings, plays_first.as_str())
        {
            out.insert(String::from("playVersion"), name);
        }
        // As the GET: only for those who may change it.
        if viewer.has_permission(MANAGE_USERS) {
            if let Some(targets) =
                requesttargets::own_json(&ctx.settings, request_targets.as_deref())
            {
                out.insert(String::from("requestTargets"), targets);
            }
        }
        drop(targets_guard);
        ctx.json(&Value::Object(out))
    })
}

/// The `playVersion` to store, `None` when the body leaves it alone.
///
/// # Errors
///
/// When it isn't the version name of a server.
async fn sent_play_version(
    ctx: &Ready<'_>,
    body: &Map<String, Value>,
) -> Result<Option<Value>, ()> {
    match body.get("playVersion") {
        None => Ok(None),
        Some(Value::String(name)) => play_version(
            ctx.state.settings.current().await.map_err(|_| ())?.as_ref(),
            name,
        )
        .map(|name| Some(Value::from(name)))
        .ok_or(()),
        Some(_) => Ok(Some(Value::Null)),
    }
}

/// The `requestTargets` to store: the stored ones with what the body
/// changes. Where requests go is a user manager's to decide, not the user's.
fn request_targets(
    ctx: &Ready<'_>,
    body: &Map<String, Value>,
    user: &UserRecord,
    viewer: &CurrentUser,
) -> Result<Option<String>, Box<Outcome>> {
    let stored = user.request_targets.as_deref();
    let Some(sent) = body.get("requestTargets") else {
        return Ok(stored.map(str::to_owned));
    };
    if !viewer.has_permission(MANAGE_USERS) {
        return Err(Box::new(ctx.error(
            403,
            "You do not have permission to change where requests go.",
        )));
    }
    requesttargets::updated(&ctx.settings, stored, sent)
        .map_err(|why| Box::new(ctx.error(400, &why)))
}

/// The user columns `/settings/main` assigns, as changes.
fn main_user_changes(
    body: &Map<String, Value>,
    user: &UserRecord,
    viewer_id: i64,
    email: &str,
) -> Changes {
    let mut changes = Changes::default();
    changes.assign(
        "username",
        body.get("username"),
        &text(user.username.as_ref()),
    );
    // The email transformer lower-cases both sides before comparing.
    if email.to_lowercase() != user.email.as_deref().unwrap_or("").to_lowercase() {
        changes.set("email", Value::from(email.to_lowercase()));
    }
    if !has_permission(user.permissions, MANAGE_USERS) && viewer_id != user.id {
        for (key, old) in [
            ("movieQuotaLimit", user.movie_quota_limit),
            ("movieQuotaDays", user.movie_quota_days),
            ("tvQuotaLimit", user.tv_quota_limit),
            ("tvQuotaDays", user.tv_quota_days),
        ] {
            changes.assign(key, body.get(key), &int(old));
        }
    }
    changes
}

/// The settings columns `/settings/main` assigns, as changes.
fn main_settings_changes(
    body: &Map<String, Value>,
    s: &UserSettingsRecord,
    threshold: Option<i64>,
    watch_ahead: Option<i64>,
) -> Changes {
    let p = &s.public;
    let mut changes = Changes::default();
    changes.assign(
        "locale",
        body.get("locale"),
        &Value::from(p.locale.as_str()),
    );
    changes.assign(
        "discoverRegion",
        body.get("discoverRegion"),
        &text(p.discover_region.as_ref()),
    );
    changes.assign(
        "streamingRegion",
        body.get("streamingRegion"),
        &text(p.streaming_region.as_ref()),
    );
    changes.assign(
        "originalLanguage",
        body.get("originalLanguage"),
        &text(p.original_language.as_ref()),
    );
    changes.assign(
        "watchlistSyncMovies",
        body.get("watchlistSyncMovies"),
        &flag(p.watchlist_sync_movies),
    );
    changes.assign(
        "watchlistSyncTv",
        body.get("watchlistSyncTv"),
        &flag(p.watchlist_sync_tv),
    );
    if let Some(v @ Value::Bool(_)) = body.get("autoCompleteSkippedEpisodeEndings") {
        changes.assign(
            "autoCompleteSkippedEpisodeEndings",
            Some(v),
            &flag(p.auto_complete_skipped_episode_endings),
        );
    }
    if let Some(t) = threshold {
        changes.assign(
            "autoCompleteSkippedEpisodeThreshold",
            Some(&Value::from(t)),
            &int(p.auto_complete_skipped_episode_threshold),
        );
    }
    if let Some(w) = watch_ahead {
        changes.assign(
            "watchAheadEpisodeCount",
            Some(&Value::from(w)),
            &int(p.watch_ahead_episode_count),
        );
    }
    // null clears it back to unset (hidden).
    if let Some(v @ (Value::Bool(_) | Value::Null)) = body.get("showAdultContent") {
        changes.assign("showAdultContent", Some(v), &flag(p.show_adult_content));
    }
    changes
}

/// The columns of a new settings row for `/settings/main` (the cascade
/// insert).
fn main_settings_columns(
    user_id: i64,
    body: &Map<String, Value>,
    threshold: Option<i64>,
    watch_ahead: Option<i64>,
) -> Vec<(&'static str, Value)> {
    let mut columns: Vec<(&str, Value)> = vec![(
        "locale",
        body.get("locale")
            .cloned()
            .unwrap_or_else(|| Value::from("")),
    )];
    for key in [
        "discoverRegion",
        "streamingRegion",
        "originalLanguage",
        "watchlistSyncMovies",
        "watchlistSyncTv",
    ] {
        columns.push((key, body.get(key).cloned().unwrap_or(Value::Null)));
    }
    if let Some(v @ Value::Bool(_)) = body.get("autoCompleteSkippedEpisodeEndings") {
        columns.push(("autoCompleteSkippedEpisodeEndings", v.clone()));
    }
    if let Some(t) = threshold {
        columns.push(("autoCompleteSkippedEpisodeThreshold", Value::from(t)));
    }
    if let Some(w) = watch_ahead {
        columns.push(("watchAheadEpisodeCount", Value::from(w)));
    }
    if let Some(v @ Value::Bool(_)) = body.get("showAdultContent") {
        columns.push(("showAdultContent", v.clone()));
    }
    columns.push(("userId", Value::from(user_id)));
    columns
}

/// The settings part of the `/settings/main` answer, in handler order.
fn main_settings_json(
    body: &Map<String, Value>,
    s: Option<&UserSettingsRecord>,
    written: bool,
    threshold: Option<i64>,
    watch_ahead: Option<i64>,
) -> Map<String, Value> {
    let mut out = Map::new();
    match (body.get("locale"), s) {
        (Some(v), _) => {
            out.insert(String::from("locale"), v.clone());
        }
        // A new row reloads the column default; an existing one leaves the
        // non-nullable column `undefined`.
        (None, None) => {
            out.insert(String::from("locale"), Value::from(""));
        }
        (None, Some(_)) => {}
    }
    for key in [
        "discoverRegion",
        "streamingRegion",
        "originalLanguage",
        "watchlistSyncMovies",
        "watchlistSyncTv",
    ] {
        echoed(&mut out, key, body.get(key), written);
    }
    let auto_complete = match body.get("autoCompleteSkippedEpisodeEndings") {
        Some(v @ Value::Bool(_)) => v.clone(),
        _ => s.map_or(Value::Null, |s| {
            flag(s.public.auto_complete_skipped_episode_endings)
        }),
    };
    out.insert(
        String::from("autoCompleteSkippedEpisodeEndings"),
        auto_complete,
    );
    out.insert(
        String::from("autoCompleteSkippedEpisodeThreshold"),
        clamped(
            threshold.or_else(|| s.and_then(|s| s.public.auto_complete_skipped_episode_threshold)),
            SKIPPED_THRESHOLD,
        ),
    );
    out.insert(
        String::from("watchAheadEpisodeCount"),
        clamped(
            watch_ahead.or_else(|| s.and_then(|s| s.public.watch_ahead_episode_count)),
            WATCH_AHEAD,
        ),
    );
    let show_adult = match body.get("showAdultContent") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Null) => false,
        _ => s.is_some_and(|s| s.public.show_adult_content == Some(true)),
    };
    out.insert(String::from("showAdultContent"), Value::Bool(show_adult));
    out
}

// ---------------------------------------------------------------------------
// POST /settings/password, /settings/permissions
// ---------------------------------------------------------------------------

/// `POST /user/{id}/settings/password`. A manager may set another user's
/// password outright; otherwise a user who has a password must give it.
fn password<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.no_query());
        let id = try_forward!(super::params::path_int(ctx, 2));
        let viewer = try_forward!(own_or_admin(ctx, id));
        let body = try_forward!(body_object(ctx));
        try_forward!(check_fields(
            body,
            &[("currentPassword", &[Kind::Text, Kind::Null])]
        ));
        let Some(new_password) = body.get("newPassword").and_then(Value::as_str) else {
            return Outcome::forward(String::from("newPassword is the validator's"));
        };
        let (user, _) = match try_forward!(load_user(ctx, id).await) {
            Ok(loaded) => loaded,
            Err(outcome) => return outcome,
        };
        if typeorm::js_length(new_password) < 8 {
            return ctx.error(400, "Password must be at least 8 characters.");
        }
        if (user.id == 1 && viewer.id != 1)
            || (has_permission(user.permissions, ADMIN) && user.id != viewer.id && viewer.id != 1)
        {
            return ctx.error(
                403,
                "You do not have permission to modify this user's password.",
            );
        }
        let overridden = viewer.has_permission(MANAGE_USERS) && viewer.id != user.id;
        if !overridden
            && !try_forward!(current_password_matches(&ctx.state.db, user.id, body)
                .await
                .map_err(|e| format!("{e:#}")))
        {
            tracing::debug!(
                "Attempt to change password for user failed. Invalid current password provided."
            );
            return ctx.error(403, "Current password is invalid.");
        }
        let hash = try_forward!(typeorm::hash_password(new_password.to_owned())
            .await
            .map_err(|e| format!("{e:#}")));
        let mut changes = Changes::default();
        changes.set("password", Value::from(hash));
        if let Err(e) = save(&ctx.state.db, user.id, &changes, Cascade::Nothing).await {
            tracing::error!("saving the password of user {} failed: {e:#}", user.id);
            return ctx.error(500, &crate::db::failure_message(&e));
        }
        if overridden {
            tracing::debug!("Password overriden by user.");
        }
        Ready::no_content()
    })
}

/// Whether `currentPassword` lets a user change their own password: a
/// user without one may set it freely, otherwise it must be given and match.
async fn current_password_matches(
    db: &Db,
    user_id: i64,
    body: &Map<String, Value>,
) -> anyhow::Result<bool> {
    let Some(stored) = db.user_password(user_id).await? else {
        return Ok(true);
    };
    match body
        .get("currentPassword")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
    {
        Some(current) => typeorm::verify_password(current, stored).await,
        None => Ok(false),
    }
}

/// `POST /user/{id}/settings/permissions`.
fn permissions<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.no_query());
        let viewer = try_forward!(ctx.authenticated(MANAGE_USERS));
        let id = try_forward!(super::params::path_int(ctx, 2));
        let body = try_forward!(body_object(ctx));
        try_forward!(check_fields(body, &[("permissions", &[Kind::Number])]));
        let Some(permissions) = try_forward!(super::params::body_int(body, "permissions")) else {
            return ctx.error(400, "permissions is required.");
        };
        let (user, _) = match try_forward!(load_user(ctx, id).await) {
            Ok(loaded) => loaded,
            Err(outcome) => return outcome,
        };
        if user.id == 1
            || viewer.id == user.id
            || !can_modify_user(user.id, user.permissions, viewer)
        {
            return ctx.error(403, "You do not have permission to modify this user");
        }
        if !can_make_permissions_change(permissions, viewer) {
            return ctx.error(
                403,
                "You do not have permission to grant this level of access",
            );
        }
        let mut changes = Changes::default();
        changes.assign(
            "permissions",
            Some(&Value::from(permissions)),
            &super::userwrite::stored_permissions(&user),
        );
        if let Err(e) = save(&ctx.state.db, user.id, &changes, Cascade::Nothing).await {
            return ctx.error(500, &crate::db::failure_message(&e));
        }
        let mut out = Map::new();
        out.insert(String::from("permissions"), Value::from(permissions));
        ctx.json(&Value::Object(out))
    })
}

// ---------------------------------------------------------------------------
// POST /settings/notifications
// ---------------------------------------------------------------------------

/// `UserSettingsNotifications` field types (besides `discordIds` and
/// `notificationTypes`).
const NOTIFICATION_FIELDS: [(&str, &[Kind]); 13] = [
    ("emailEnabled", &[Kind::Bool]),
    ("pgpKey", &[Kind::Text, Kind::Null]),
    ("discordEnabled", &[Kind::Bool]),
    ("discordEnabledTypes", &[Kind::Number, Kind::Null]),
    ("pushbulletAccessToken", &[Kind::Text, Kind::Null]),
    ("pushoverApplicationToken", &[Kind::Text, Kind::Null]),
    ("pushoverUserKey", &[Kind::Text, Kind::Null]),
    ("pushoverSound", &[Kind::Text, Kind::Null]),
    ("telegramEnabled", &[Kind::Bool]),
    ("telegramBotUsername", &[Kind::Text, Kind::Null]),
    ("telegramChatId", &[Kind::Text, Kind::Null]),
    ("telegramMessageThreadId", &[Kind::Text, Kind::Null]),
    ("telegramSendSilently", &[Kind::Bool, Kind::Null]),
];

/// The plain columns `/settings/notifications` copies from the body, in
/// response order (`pgpKey` and `discordIds` come first, separately).
const NOTIFICATION_COLUMNS: [&str; 7] = [
    "pushbulletAccessToken",
    "pushoverApplicationToken",
    "pushoverUserKey",
    "pushoverSound",
    "telegramChatId",
    "telegramMessageThreadId",
    "telegramSendSilently",
];

/// The validated body parts of `/settings/notifications`.
struct NotificationBody<'b> {
    body: &'b Map<String, Value>,
    discord_ids: Vec<Value>,
    types: Option<&'b Map<String, Value>>,
}

fn notification_body(body: &Map<String, Value>) -> Result<NotificationBody<'_>, super::Fallback> {
    let discord_ids = match body.get("discordIds") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(ids)) if ids.iter().all(Value::is_string) => ids
            .iter()
            .filter(|id| id.as_str() != Some(""))
            .cloned()
            .collect(),
        Some(_) => return Err(String::from("discordIds that aren't strings").into()),
    };
    check_fields(body, &NOTIFICATION_FIELDS)?;
    let types = match body.get("notificationTypes") {
        None => None,
        Some(Value::Object(types)) if types.values().all(|v| v.as_i64().is_some()) => Some(types),
        Some(_) => return Err(String::from("notificationTypes this port doesn't take").into()),
    };
    Ok(NotificationBody {
        body,
        discord_ids,
        types,
    })
}

/// `POST /user/{id}/settings/notifications`.
fn notifications<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.no_query());
        let id = try_forward!(super::params::path_int(ctx, 2));
        let viewer = try_forward!(own_or_admin(ctx, id));
        let body = try_forward!(body_object(ctx));
        let parsed = try_forward!(notification_body(body));
        let (user, settings) = match try_forward!(load_user(ctx, id).await) {
            Ok(loaded) => loaded,
            Err(outcome) => return outcome,
        };
        if (user.id == 1 && viewer.id != 1) || !can_modify_user(user.id, user.permissions, viewer) {
            return ctx.error(403, OWNER_ONLY);
        }
        let out = match settings.as_ref() {
            Some(s) => update_notifications(ctx, s, &parsed).await,
            // `new UserSettings({ user: req.user })`, but the cascade from
            // the saved user writes the row as theirs.
            None => insert_notifications(ctx, &user, &parsed).await,
        };
        match out {
            Ok(out) => ctx.json(&Value::Object(out)),
            Err(outcome) => outcome,
        }
    })
}

/// The existing row: assign, merge the types, save the differences. The
/// answer when that fails: forwarded before the save, a 500 once it ran.
async fn update_notifications(
    ctx: &Ready<'_>,
    s: &UserSettingsRecord,
    parsed: &NotificationBody<'_>,
) -> Result<Map<String, Value>, Outcome> {
    let body = parsed.body;
    let mut types = match crate::user::notification_types(s.public.notification_types.as_deref()) {
        Ok(Value::Object(types)) => types,
        Ok(_) => Map::new(),
        Err(why) => return Err(Outcome::forward(why)),
    };
    let stored_types = typeorm::notification_types_to(&mut types.clone());
    if let Some(new) = parsed.types {
        for (k, v) in new {
            types.insert(k.clone(), v.clone());
        }
    }
    let new_types = typeorm::notification_types_to(&mut types);
    let mut changes = Changes::default();
    changes.assign("pgpKey", body.get("pgpKey"), &text(s.pgp_key.as_ref()));
    // `jsonArrayTransformer`: the stored side compares as `to(from(raw))`,
    // and a `null` there makes any array a change.
    let stored_ids = typeorm::json_array_to(&crate::user::discord_ids(s.discord_ids.as_deref()));
    let new_ids = typeorm::discord_ids_to(&parsed.discord_ids);
    if stored_ids.is_null() || !typeorm::strict_eq(&new_ids, &stored_ids) {
        changes.set("discordIds", new_ids);
    }
    let olds = [
        text(s.pushbullet_access_token.as_ref()),
        text(s.pushover_application_token.as_ref()),
        text(s.pushover_user_key.as_ref()),
        text(s.pushover_sound.as_ref()),
        text(s.telegram_chat_id.as_ref()),
        text(s.telegram_message_thread_id.as_ref()),
        flag(s.telegram_send_silently),
    ];
    for (key, old) in NOTIFICATION_COLUMNS.iter().zip(olds.iter()) {
        changes.assign(key, body.get(*key), old);
    }
    if new_types != stored_types {
        changes.set("notificationTypes", Value::from(new_types));
    }
    let written = changes.any() || typeorm::settings_change_by_itself(s);
    let update = changes
        .update_sql("user_settings", s.id, false)
        .map_err(|e| Outcome::forward(format!("{e:#}")))?;
    if let Err(e) = typeorm::run(&ctx.state.db, update).await {
        tracing::error!("saving the notification settings failed: {e:#}");
        return Err(ctx.error(500, &crate::db::failure_message(&e)));
    }
    let mut out = Map::new();
    echoed(&mut out, "pgpKey", body.get("pgpKey"), written);
    out.insert(
        String::from("discordIds"),
        Value::Array(parsed.discord_ids.clone()),
    );
    for key in NOTIFICATION_COLUMNS {
        echoed(&mut out, key, body.get(key), written);
    }
    out.insert(String::from("notificationTypes"), Value::Object(types));
    Ok(out)
}

/// No row yet: the cascade inserts one from the body. A failed insert is
/// answered here.
async fn insert_notifications(
    ctx: &Ready<'_>,
    user: &UserRecord,
    parsed: &NotificationBody<'_>,
) -> Result<Map<String, Value>, Outcome> {
    let body = parsed.body;
    let field = |k: &str| body.get(k).cloned().unwrap_or(Value::Null);
    let types = parsed.types.map(|t| {
        let mut t = t.clone();
        let stored = typeorm::notification_types_to(&mut t);
        (t, stored)
    });
    let mut columns: Vec<(&str, Value)> = vec![
        ("locale", Value::from("")),
        ("pgpKey", field("pgpKey")),
        ("discordIds", typeorm::discord_ids_to(&parsed.discord_ids)),
    ];
    for key in NOTIFICATION_COLUMNS {
        if key != "pushoverSound" {
            columns.push((key, field(key)));
        }
    }
    columns.push((
        "notificationTypes",
        types
            .as_ref()
            .map_or(Value::Null, |(_, stored)| Value::from(stored.as_str())),
    ));
    columns.push(("userId", Value::from(user.id)));
    if let Err(e) = typeorm::insert(&ctx.state.db, "user_settings", &columns).await {
        tracing::error!("creating the notification settings failed: {e:#}");
        return Err(ctx.error(500, &crate::db::failure_message(&e)));
    }
    let mut out = Map::new();
    out.insert(String::from("pgpKey"), field("pgpKey"));
    out.insert(
        String::from("discordIds"),
        Value::Array(parsed.discord_ids.clone()),
    );
    for key in NOTIFICATION_COLUMNS {
        let value = if key == "pushoverSound" {
            Value::Null
        } else {
            field(key)
        };
        out.insert(String::from(key), value);
    }
    out.insert(
        String::from("notificationTypes"),
        types.map_or(Value::Null, |(t, _)| Value::Object(t)),
    );
    Ok(out)
}

// ---------------------------------------------------------------------------
// POST /settings/discover
// ---------------------------------------------------------------------------

/// Whether the validator lets these filter defaults through: known keys
/// with the schema's types (an empty string passes it, zod rejects it).
fn filter_schema_ok(body: &Map<String, Value>) -> bool {
    body.iter().all(|(k, v)| {
        let mut probe = Map::new();
        let v = if v.as_str() == Some("") {
            Value::from("x")
        } else {
            v.clone()
        };
        probe.insert(k.clone(), v);
        typeorm::parse_filter_defaults(&probe).is_some()
    })
}

/// `POST /user/{id}/settings/discover`.
fn discover<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.no_query());
        let id = try_forward!(super::params::path_int(ctx, 2));
        let viewer = try_forward!(own_or_admin(ctx, id));
        let body = try_forward!(body_object(ctx));
        if !filter_schema_ok(body) {
            return Outcome::forward(String::from("keys or types the validator rejects"));
        }
        let exists = try_db!(
            ctx.state
                .db
                .scalar(
                    r#"SELECT COUNT(*) FROM "user" WHERE "id" = ?1"#,
                    &[Bind::Int(id)],
                )
                .await
        );
        if exists == 0 {
            return ctx.error(404, "User not found.");
        }
        if (id == 1 && viewer.id != 1) || !try_forward!(may_modify(ctx, id, viewer).await) {
            return ctx.error(403, OWNER_ONLY);
        }
        let Some(parsed) = typeorm::parse_filter_defaults(body) else {
            return ctx.error(400, "Invalid discover filter defaults.");
        };
        // `ensureUserSettings` may insert the row: no forwarding from here.
        let settings_id = match typeorm::ensure_user_settings(&ctx.state.db, id).await {
            Ok(Some(settings_id)) => settings_id,
            Ok(None) => return ctx.error(500, "User not found"),
            Err(e) => return ctx.error(500, &crate::db::failure_message(&e)),
        };
        let stored = match ctx
            .state
            .db
            .rows(
                r#"SELECT "discoverFilterDefaults" FROM "user_settings" WHERE "id" = ?1"#,
                &[Bind::Int(settings_id)],
            )
            .await
        {
            Ok(stored) => stored,
            Err(e) => return ctx.error(500, &crate::db::failure_message(&e)),
        };
        let stored = stored
            .first()
            .and_then(|r| r.get("discoverFilterDefaults"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let as_stored = |m: &Value| match m {
            Value::Object(m) if !m.is_empty() => {
                Value::from(serde_json::to_string(m).unwrap_or_default())
            }
            Value::Object(_)
            | Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Array(_) => Value::Null,
        };
        let old = as_stored(&crate::user::discover_filter_defaults(stored.as_deref()));
        let new = as_stored(&Value::Object(parsed.clone()));
        if old.is_null() || !typeorm::strict_eq(&new, &old) {
            let mut changes = Changes::default();
            changes.set("discoverFilterDefaults", new);
            let update = fail_on_err!(
                ctx,
                changes
                    .update_sql("user_settings", settings_id, false)
                    .map_err(|e| format!("{e:#}"))
            );
            if let Err(e) = typeorm::run(&ctx.state.db, update).await {
                return ctx.error(500, &format!("{e:#}"));
            }
        }
        ctx.json(&Value::Object(parsed))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbtx::scratch;
    use serde_json::json;

    #[test]
    fn echo_rules() {
        let mut out = Map::new();
        echoed(&mut out, "a", Some(&json!("x")), false);
        echoed(&mut out, "b", None, true);
        echoed(&mut out, "c", None, false);
        assert_eq!(
            Value::Object(out),
            json!({"a": "x", "b": null}),
            "assigned, null-filled, omitted"
        );
    }

    #[test]
    fn main_settings_for_a_new_row() {
        let body = json!({"discoverRegion": "US", "autoCompleteSkippedEpisodeEndings": null});
        let body = body.as_object().cloned().unwrap_or_default();
        let out = main_settings_json(&body, None, true, None, Some(80));
        assert_eq!(
            serde_json::to_string(&out).unwrap_or_default(),
            r#"{"locale":"","discoverRegion":"US","streamingRegion":null,"originalLanguage":null,"watchlistSyncMovies":null,"watchlistSyncTv":null,"autoCompleteSkippedEpisodeEndings":null,"autoCompleteSkippedEpisodeThreshold":50,"watchAheadEpisodeCount":50,"showAdultContent":false}"#,
            "defaults and clamping"
        );
    }

    #[test]
    fn notification_body_checks() {
        let body = json!({"discordIds": ["1", "", "2"], "notificationTypes": {"email": 4}});
        let body = body.as_object().cloned().unwrap_or_default();
        let parsed = notification_body(&body);
        assert_eq!(
            parsed.as_ref().map(|p| p.discord_ids.clone()).ok(),
            Some(vec![json!("1"), json!("2")]),
            "empty ids dropped"
        );
        let bad = json!({"discordIds": [1]});
        let bad = bad.as_object().cloned().unwrap_or_default();
        assert!(notification_body(&bad).is_err(), "non-string ids");
    }

    #[test]
    fn filter_schema() {
        let ok = json!({"genre": "", "ignoreWatched": true});
        assert!(
            filter_schema_ok(&ok.as_object().cloned().unwrap_or_default()),
            "empty strings pass the validator"
        );
        let bad = json!({"ignoreWatched": ""});
        assert!(
            !filter_schema_ok(&bad.as_object().cloned().unwrap_or_default()),
            "a string for a boolean"
        );
    }

    #[tokio::test]
    async fn a_self_password_change_needs_the_current_password() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("password-change").await?;
        let db = &scratch.db;
        let hash = typeorm::hash_password(String::from("current-password")).await?;
        scratch::run(
            db,
            &[
                &format!(
                    r#"INSERT INTO "user" ("id", "email", "avatar", "password") VALUES (2, 'self@example.test', '', '{hash}')"#
                ),
                r#"INSERT INTO "user" ("id", "email", "avatar", "password") VALUES (3, 'plex@example.test', '', NULL)"#,
            ],
        )
        .await?;
        let check = |user: i64, body: Value| async move {
            let body = body.as_object().cloned().unwrap_or_default();
            current_password_matches(db, user, &body).await
        };
        assert!(!check(2, json!({})).await?, "missing");
        assert!(!check(2, json!({"currentPassword": null})).await?, "null");
        assert!(!check(2, json!({"currentPassword": ""})).await?, "empty");
        assert!(
            !check(2, json!({"currentPassword": "wrong-password"})).await?,
            "wrong"
        );
        assert!(
            check(2, json!({"currentPassword": "current-password"})).await?,
            "matching"
        );
        assert!(check(3, json!({})).await?, "no password set yet");
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_settings_write_keeps_the_user_row() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("usersettings").await?;
        let db = &scratch.db;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "user" ("id", "email", "username", "avatar") VALUES (1, 'owner@example.test', 'before', '')"#,
                r#"INSERT INTO "user_settings" ("id", "locale", "userId") VALUES (1, 'en', 1)"#,
                r#"CREATE TRIGGER "refuse_settings" BEFORE UPDATE ON "user_settings" BEGIN SELECT RAISE(ABORT, 'settings update refused'); END"#,
            ],
        )
        .await?;
        let mut user = Changes::default();
        user.set("username", json!("after"));
        let mut settings = Changes::default();
        settings.set("locale", json!("de"));
        assert!(
            save(db, 1, &user, Cascade::Update(1, &settings))
                .await
                .is_err(),
            "the settings update fails"
        );
        let name = r#"SELECT "username" FROM "user" WHERE "id" = 1"#;
        let stored = db.rows(name, &[]).await?;
        assert_eq!(
            stored.first().and_then(|r| r.get("username")),
            Some(&json!("before")),
            "the user update rolled back"
        );

        scratch::run(db, &[r#"DROP TRIGGER "refuse_settings""#]).await?;
        save(db, 1, &user, Cascade::Update(1, &settings)).await?;
        let stored = db.rows(name, &[]).await?;
        assert_eq!(
            stored.first().and_then(|r| r.get("username")),
            Some(&json!("after")),
            "saved together"
        );
        Ok(())
    }

    #[tokio::test]
    async fn users_choose_the_version_played_first() -> anyhow::Result<()> {
        use crate::routes::testkit::Kit;
        let scratch = scratch::sqlite("usersettings-version").await?;
        let db = &scratch.db;
        scratch::run(
            db,
            &[r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES
                (1, 'owner@example.test', '', 2), (2, 'user@example.test', '', 32), (3, 'other@example.test', '', 32)"#],
        )
        .await?;
        let named = Kit::new(
            "usersettings-version",
            db.clone(),
            json!({
                "radarr": [{"id": 0, "isDefault": true}, {"id": 1, "buttonLabel": "Türkçe Dublaj"}],
                "sonarr": [{"id": 1, "buttonLabel": "Kids"}],
            }),
        )?;
        // A preference write revalidates against the live settings after
        // acquiring the label lock, independently of the request snapshot.
        named
            .state
            .settings
            .update(|doc| *doc = named.settings.data().clone())
            .await?;
        let uri = "/api/v1/user/2/settings/main";
        let save = |kit, viewer, version: Value| {
            let kit: &Kit = kit;
            let body = json!({"username": "user", "playVersion": version});
            kit.call(main, (Method::POST, uri), Some(viewer), Some(body))
        };
        let read = |kit, viewer| {
            let kit: &Kit = kit;
            let get = (Method::GET, uri);
            kit.call(super::super::usersettings::main, get, Some(viewer), None)
        };
        let version = |answer: &(u16, Value)| answer.1.get("playVersion").cloned();
        let (owner, user, other) = ((1, 2), (2, 32), (3, 32));

        assert_eq!(
            version(&read(&named, user).await?),
            Some(Value::Null),
            "as the library orders them"
        );
        // The first save makes the settings row, the later ones change it.
        for (viewer, sent, stored) in [
            (user, json!("türkçe dublaj"), json!("Türkçe Dublaj")),
            (user, json!("Kids"), json!("Kids")),
            (owner, json!("Standard"), json!("standard")),
            (owner, Value::Null, Value::Null),
            (user, json!("Kids"), json!("Kids")),
        ] {
            let saved = save(&named, viewer, sent.clone()).await?;
            assert_eq!(saved.0, 200, "{sent}: {}", saved.1);
            assert_eq!(version(&saved), Some(stored.clone()), "{sent}: answered");
            let seen = read(&named, user).await?;
            assert_eq!(version(&seen), Some(stored), "{sent}: read");
        }
        assert_eq!(
            save(&named, other, json!("standard")).await?.0,
            403,
            "not theirs"
        );
        assert_eq!(
            save(&named, user, json!("Dub")).await?.0,
            400,
            "no such name"
        );
        let silent = named
            .call(
                main,
                (Method::POST, uri),
                Some(user),
                Some(json!({"username": "new"})),
            )
            .await?;
        assert_eq!(
            version(&silent),
            Some(json!("Kids")),
            "older clients keep it"
        );

        named
            .state
            .settings
            .update(|doc| {
                crate::settings::merge(doc, json!({"sonarr": []}));
            })
            .await?;
        assert_eq!(
            save(&named, user, json!("Kids")).await?.0,
            400,
            "stale request snapshot"
        );

        // The server is gone, and then every named one.
        let renamed = Kit::new(
            "usersettings-version-gone",
            db.clone(),
            json!({"radarr": [{"id": 1, "buttonLabel": "Türkçe Dublaj"}]}),
        )?;
        assert_eq!(
            version(&read(&renamed, user).await?),
            Some(Value::Null),
            "gone"
        );
        let plain = Kit::new("usersettings-version-plain", db.clone(), json!({}))?;
        assert_eq!(version(&read(&plain, user).await?), None, "nobody is asked");
        Ok(())
    }

    #[tokio::test]
    async fn only_a_user_manager_decides_where_requests_go() -> anyhow::Result<()> {
        use crate::routes::testkit::Kit;
        let scratch = scratch::sqlite("usersettings-targets").await?;
        let db = &scratch.db;
        scratch::run(
            db,
            &[r#"INSERT INTO "user" ("id", "email", "username", "avatar", "permissions") VALUES
                (1, 'owner@example.test', 'owner', '', 2), (2, 'manager@example.test', 'manager', '', 8), (3, 'user@example.test', 'user', '', 32)"#],
        )
        .await?;
        let servers = json!([{"id": 0, "isDefault": true}, {"id": 1, "buttonLabel": "Dub"}]);
        let labelled = Kit::new(
            "usersettings-targets",
            db.clone(),
            json!({"radarr": servers, "main": {"defaultRequestTargets": {"movie": [1], "tv": ["standard"]}}}),
        )?;
        labelled
            .state
            .settings
            .update(|doc| *doc = labelled.settings.data().clone())
            .await?;
        let uri = "/api/v1/user/3/settings/main";
        let save = |kit, viewer, body: Value| {
            let kit: &Kit = kit;
            kit.call(main, (Method::POST, uri), Some(viewer), Some(body))
        };
        let read = |kit, viewer| {
            let kit: &Kit = kit;
            let get = (Method::GET, uri);
            kit.call(super::super::usersettings::main, get, Some(viewer), None)
        };
        let me = |kit| {
            let kit: &Kit = kit;
            let get = (Method::GET, "/api/v1/auth/me");
            kit.call(super::super::auth_me_native, get, Some((3, 32)), None)
        };
        let key = |answer: &(u16, Value), key: &str| answer.1.get(key).cloned();
        let (user, manager) = ((3, 32), (2, 8));
        let sent = |targets: Value| json!({"username": "new", "requestTargets": targets});

        let default = Some(json!({"movie": null, "tv": null}));
        let seen = read(&labelled, manager).await?;
        assert_eq!(key(&seen, "requestTargets"), default, "the default");
        assert_eq!(
            key(&me(&labelled).await?, "effectiveRequestTargets"),
            Some(json!({"movie": [1], "tv": ["standard"]})),
            "which is in effect"
        );

        let refused = save(&labelled, user, sent(json!({"movie": ["standard"]}))).await?;
        assert_eq!(refused.0, 403, "not the user's own: {}", refused.1);
        for bad in [
            json!({"movie": []}),
            json!({"movie": [2]}),
            json!({"tv": [1]}),
        ] {
            let refused = save(&labelled, manager, sent(bad.clone())).await?;
            assert_eq!(refused.0, 400, "{bad}: {}", refused.1);
        }
        let names = r#"SELECT "username" FROM "user" WHERE "id" = 3"#;
        let name = db.rows(names, &[]).await?;
        assert_eq!(
            name.first().and_then(|r| r.get("username")),
            Some(&json!("user")),
            "a refused save changes nothing"
        );

        let both = json!({"movie": ["standard", 1], "tv": null});
        let saved = save(&labelled, manager, sent(both.clone())).await?;
        assert_eq!(saved.0, 200, "{}", saved.1);
        assert_eq!(key(&saved, "requestTargets"), Some(both.clone()), "saved");
        let seen = read(&labelled, manager).await?;
        assert_eq!(key(&seen, "requestTargets"), Some(both.clone()), "and read");
        assert_eq!(
            key(&me(&labelled).await?, "effectiveRequestTargets"),
            Some(json!({"movie": ["standard", 1], "tv": ["standard"]})),
            "in effect"
        );
        // The user's own save leaves them alone, also when it sends all that
        // was read.
        let own = read(&labelled, user).await?;
        assert_eq!(key(&own, "requestTargets"), None, "not theirs to see");
        let mut whole = own.1;
        crate::settings::merge(&mut whole, json!({"username": "newer", "locale": "de"}));
        let own = save(&labelled, user, whole).await?;
        assert_eq!(own.0, 200, "what was read can be sent: {}", own.1);
        assert_eq!(key(&own, "requestTargets"), None, "nor in the answer");
        let seen = read(&labelled, manager).await?;
        assert_eq!(key(&seen, "requestTargets"), Some(both), "kept");

        let clear = json!({"movie": null, "tv": null});
        let saved = save(&labelled, manager, sent(clear)).await?;
        assert_eq!(key(&saved, "requestTargets"), default, "the default again");
        let stored = r#"SELECT COUNT(*) FROM "user" WHERE "requestTargets" IS NOT NULL"#;
        assert_eq!(scratch::ints(db, stored).await?, [0], "nothing is stored");

        let (movie, tv) = tokio::join!(
            save(&labelled, manager, sent(json!({"movie":[1]}))),
            save(&labelled, manager, sent(json!({"tv":["standard"]})))
        );
        assert_eq!((movie?.0, tv?.0), (200, 200));
        assert_eq!(
            key(&read(&labelled, manager).await?, "requestTargets"),
            Some(json!({"movie":[1],"tv":["standard"]}))
        );
        labelled
            .state
            .settings
            .update(|doc| crate::settings::merge(doc, json!({"radarr":[]})))
            .await?;
        assert_eq!(
            save(&labelled, manager, sent(json!({"movie":[1]})))
                .await?
                .0,
            400,
            "cannot restore a retired server"
        );
        save(&labelled, manager, sent(json!({"movie":null,"tv":null}))).await?;

        // Without a labelled server nothing about it is answered.
        let plain = Kit::new(
            "usersettings-plain",
            db.clone(),
            json!({"radarr": [{"id": 0}]}),
        )?;
        for answer in [
            read(&plain, user).await?,
            save(&plain, user, json!({"username": "user"})).await?,
            me(&plain).await?,
        ] {
            assert_eq!(answer.0, 200, "{}", answer.1);
            assert_eq!(key(&answer, "requestTargets"), None, "no targets");
            assert_eq!(key(&answer, "effectiveRequestTargets"), None, "none");
        }
        Ok(())
    }
}
