//! `/settings/silo` writes and the reads that go to the Silo server, and
//! `POST /user/import-from-silo`: the Silo counterparts of the Jellyfin
//! settings routes and import.
//!
//! `GET /settings/silo/library` answers from settings.json like the other
//! sections (`routes::settings`). Unlike Jellyfin's, the server key never
//! leaves: `GET /settings/silo` masks it, and saving the mask keeps it.

use axum::http::Method;
use serde_json::{Map, Value};

use super::nodestate::{
    admin, assign, fits, mutate, object_body_or_empty, opt, Field, NativeFut, Ty,
};
use super::plexsettings::{library_toggle, merge_libraries};
use super::{Outcome, Ready, Table};
use crate::db::Bind;
use crate::silo::{AdminUser, Silo, SiloError};

/// This module's routes.
pub(super) const ROUTES: &Table = &[
    ("/api/v1/settings/silo", Method::GET, get),
    ("/api/v1/settings/silo", Method::POST, save),
    (
        "/api/v1/settings/silo/library/sync",
        Method::POST,
        library_sync,
    ),
    ("/api/v1/settings/silo/library/{id}", Method::PUT, library),
    ("/api/v1/settings/silo/users", Method::GET, users),
    ("/api/v1/user/import-from-silo", Method::POST, import),
];

/// `SiloSettings` in the spec (`name`, `libraries`, `serverId` are
/// read-only).
const SILO_FIELDS: [Field; 6] = [
    opt("ip", Ty::Str),
    opt("port", Ty::Num),
    opt("useSsl", Ty::Bool),
    opt("urlBase", Ty::Str),
    opt("externalHostname", Ty::Str),
    opt("apiKey", Ty::Str),
];

/// What stands in for a saved key.
const MASK: &str = "********";

/// `Permission.MANAGE_USERS`.
const MANAGE_USERS: i64 = 8;

/// What a failed call to Silo answers: no answer is a 502
/// `CONNECTION_ERROR` (`INVALID_URL` while testing an address), a refused
/// credential `INVALID_AUTH_TOKEN`.
fn failed(ctx: &Ready<'_>, e: &SiloError, testing: bool) -> Outcome {
    tracing::error!("Something went wrong talking to Silo: {e}");
    match e {
        SiloError::Unreachable(_) => ctx.error(
            502,
            if testing {
                "INVALID_URL"
            } else {
                "CONNECTION_ERROR"
            },
        ),
        SiloError::Problem(p) if p.status == 401 || p.status == 403 => {
            ctx.error(p.status, "INVALID_AUTH_TOKEN")
        }
        SiloError::Problem(p) if p.status == 404 && testing => ctx.error(404, "INVALID_URL"),
        SiloError::Problem(p) if p.status == 429 => ctx.error(429, "RATE_LIMITED"),
        SiloError::Problem(_) | SiloError::Unexpected(_) => ctx.error(502, "CONNECTION_ERROR"),
    }
}

/// Check that a server and key are usable: the server's identity, and an
/// administrator's key the catalog listing admits.
async fn check(silo: &Silo) -> Result<crate::silo::ServerIdentity, SiloError> {
    let identity = silo.identity().await?;
    let capabilities = silo.admin_catalog_capabilities().await?;
    let listed = capabilities.get("item_listing") == Some(&Value::Bool(true))
        && capabilities.get("allowed") != Some(&Value::Bool(false));
    if !listed {
        return Err(SiloError::Unexpected(String::from(
            "this Silo server doesn't offer the catalog listing Foreseerr scans",
        )));
    }
    Ok(identity)
}

/// The section as the browser sees it: the key masked.
fn masked(section: &Map<String, Value>) -> Value {
    let mut out = section.clone();
    if let Some(key) = out.get_mut("apiKey") {
        let set = key.as_str().is_some_and(|k| !k.is_empty());
        *key = Value::from(if set { MASK } else { "" });
    }
    Value::Object(out)
}

/// `GET /settings/silo`.
fn get<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(async move {
        if let Err(why) = admin(ctx) {
            return Outcome::forward(why);
        }
        ctx.settings
            .get("/silo")
            .and_then(Value::as_object)
            .map_or_else(
                || Outcome::forward(String::from("settings.silo isn't an object")),
                |section| ctx.json(&masked(section)),
            )
    })
}

/// `POST /settings/silo`: test the merged settings, then save the body with
/// the server's id and name.
fn save<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(async move {
        if let Err(why) = admin(ctx) {
            return Outcome::forward(why);
        }
        let body = match object_body_or_empty(ctx) {
            Ok(body) => body,
            Err(why) => return Outcome::forward(why),
        };
        if !fits(body, &SILO_FIELDS, &["name", "libraries", "serverId"]) {
            return Outcome::forward(String::from("a body the validator may reject"));
        }
        let mut body = body.clone();
        for key in ["name", "libraries", "serverId"] {
            body.shift_remove(key);
        }
        if body.get("apiKey").and_then(Value::as_str) == Some(MASK) {
            body.shift_remove("apiKey");
        }
        let Some(current) = ctx.settings.get("/silo").and_then(Value::as_object) else {
            return Outcome::forward(String::from("settings.silo isn't an object"));
        };
        let mut temp = current.clone();
        assign(&mut temp, &body);
        let temp = Value::Object(temp);
        let silo = Silo::new(
            ctx.state.outbound.clone(),
            &crate::silo::hostname_of(&temp),
            temp.get("apiKey").and_then(Value::as_str),
        );
        let identity = match check(&silo).await {
            Ok(identity) => identity,
            Err(e) => return failed(ctx, &e, true),
        };
        let name = silo
            .server_name()
            .await
            .unwrap_or_else(|_| String::from("Silo"));
        let saved = mutate(ctx, |doc| {
            let Some(settings) = doc.get_mut("silo").and_then(Value::as_object_mut) else {
                return Err(Box::new(Outcome::forward(String::from(
                    "settings.silo isn't an object",
                ))));
            };
            assign(settings, &body);
            settings.insert(
                String::from("serverId"),
                Value::from(identity.server_id.as_str()),
            );
            settings.insert(String::from("name"), Value::from(name.as_str()));
            Ok(masked(settings))
        })
        .await;
        match saved {
            Ok(saved) => ctx.json(&saved),
            Err(outcome) => outcome,
        }
    })
}

/// `POST /settings/silo/library/sync`: the server's movie, series and mixed
/// libraries, with the enabled flags kept.
fn library_sync<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(async move {
        if let Err(why) = admin(ctx) {
            return Outcome::forward(why);
        }
        let Some(existing) = ctx
            .settings
            .get("/silo/libraries")
            .and_then(Value::as_array)
            .cloned()
        else {
            return Outcome::forward(String::from("silo.libraries isn't a list"));
        };
        let silo = Silo::from_settings(ctx.state.outbound.clone(), &ctx.settings);
        let found = match silo.libraries().await {
            Ok(found) => found,
            Err(e) => return failed(ctx, &e, false),
        };
        let found: Vec<Value> = found
            .iter()
            .filter(|l| l.enabled && l.is_video())
            .map(|l| {
                serde_json::json!({
                    "key": l.id,
                    "title": l.name,
                    "type": l.foreseerr_type(),
                })
            })
            .collect();
        if found.is_empty() {
            return ctx.error(404, "SYNC_ERROR_NO_LIBRARIES");
        }
        let Some(libraries) = merge_libraries(&found, &existing) else {
            return Outcome::forward(String::from("a null library"));
        };
        let saved = mutate(ctx, |doc| {
            if let Some(settings) = doc.get_mut("silo").and_then(Value::as_object_mut) {
                settings.insert(String::from("libraries"), Value::Array(libraries.clone()));
            }
            Ok(())
        })
        .await;
        if let Err(outcome) = saved {
            return outcome;
        }
        ctx.json(&Value::Array(libraries))
    })
}

/// `PUT /settings/silo/library/{id}`.
fn library<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(library_toggle(ctx, "silo"))
}

/// The Silo accounts, as the import list shows them.
fn entry(user: &AdminUser) -> Value {
    super::authsilo::import_entry(user)
}

/// `GET /settings/silo/users`: every enabled Silo account.
fn users<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(async move {
        if let Err(why) = admin(ctx) {
            return Outcome::forward(why);
        }
        let silo = Silo::from_settings(ctx.state.outbound.clone(), &ctx.settings);
        match silo.admin_users().await {
            Ok(list) => ctx.json(&Value::Array(
                list.iter().filter(|u| u.enabled).map(entry).collect(),
            )),
            Err(e) => failed(ctx, &e, false),
        }
    })
}

/// `POST /user/import-from-silo`: a user for each listed Silo account that
/// isn't linked yet, acting for the account's primary profile.
fn import<'a>(ctx: &'a Ready<'a>) -> NativeFut<'a> {
    Box::pin(async move {
        if let Err(why) = ctx.no_query() {
            return Outcome::forward(why);
        }
        if let Err(why) = ctx.authenticated(MANAGE_USERS) {
            return Outcome::forward(why);
        }
        if ctx
            .settings
            .get("/main/mediaServerType")
            .and_then(Value::as_i64)
            != Some(crate::silo::SERVER_TYPE)
        {
            return ctx.error(500, "Silo is not the media server.");
        }
        let Some(Value::Object(body)) = &ctx.body else {
            return Outcome::forward(String::from("a body that isn't an object"));
        };
        let Some(ids) = body
            .get("siloUserIds")
            .and_then(Value::as_array)
            .and_then(|ids| ids.iter().map(Value::as_str).collect::<Option<Vec<&str>>>())
        else {
            return Outcome::forward(String::from("siloUserIds isn't a list of strings"));
        };
        let Some(default_permissions) = ctx
            .settings
            .get("/main/defaultPermissions")
            .filter(|v| v.as_i64().is_some())
            .cloned()
        else {
            return Outcome::forward(String::from("defaultPermissions isn't an integer"));
        };
        let silo = Silo::from_settings(ctx.state.outbound.clone(), &ctx.settings);
        let accounts = match silo.admin_users().await {
            Ok(accounts) => accounts,
            Err(e) => return failed(ctx, &e, false),
        };
        let mut created = Vec::new();
        let mut done: Vec<&str> = Vec::new();
        for id in ids {
            if done.contains(&id) {
                continue;
            }
            done.push(id);
            let Some(account) = accounts.iter().find(|a| a.id == id) else {
                return ctx.error(404, &format!("Silo has no account {id}."));
            };
            let linked = ctx
                .state
                .db
                .scalar(
                    r#"SELECT COUNT(*) FROM "user" WHERE "siloUserId" = ?1"#,
                    &[Bind::Text(account.id.clone())],
                )
                .await;
            match linked {
                Ok(0) => {}
                Ok(_) => continue,
                Err(e) => return ctx.error(500, &format!("{e:#}")),
            }
            let profile = match silo.admin_user_profiles(&account.id).await {
                Ok(profiles) => crate::silo::primary_profile(&profiles).map(|p| p.id.clone()),
                Err(e) => return failed(ctx, &e, false),
            };
            match import_one(ctx, account, profile, &default_permissions).await {
                Ok(user) => created.push(user),
                // The users saved before stay.
                Err(e) => return ctx.error(500, &crate::db::failure_message(&e)),
            }
        }
        ctx.json_with(201, &Value::Array(created))
    })
}

async fn import_one(
    ctx: &Ready<'_>,
    account: &AdminUser,
    profile: Option<String>,
    permissions: &Value,
) -> anyhow::Result<Value> {
    let email = if account.email.is_empty() {
        account.username.to_lowercase()
    } else {
        account.email.to_lowercase()
    };
    let avatar = crate::typeorm::gravatar_url(&email);
    let id = crate::typeorm::insert(
        &ctx.state.db,
        "user",
        &[
            ("email", Value::from(email.as_str())),
            ("siloUsername", Value::from(account.username.as_str())),
            ("siloUserId", Value::from(account.id.as_str())),
            ("siloProfileId", profile.map_or(Value::Null, Value::from)),
            ("permissions", permissions.clone()),
            ("avatar", Value::from(avatar.as_str())),
            ("userType", Value::from(crate::silo::USER_TYPE)),
        ],
    )
    .await?;
    let mut out = Map::new();
    out.insert(String::from("warnings"), Value::Array(Vec::new()));
    out.insert(String::from("permissions"), permissions.clone());
    out.insert(String::from("email"), Value::from(email));
    out.insert(
        String::from("siloUsername"),
        Value::from(account.username.as_str()),
    );
    out.insert(String::from("siloUserId"), Value::from(account.id.as_str()));
    out.insert(String::from("avatar"), Value::from(avatar));
    out.insert(
        String::from("userType"),
        Value::from(crate::silo::USER_TYPE),
    );
    super::userwrite::append_created(
        ctx,
        &mut out,
        id,
        &[
            "plexUsername",
            "jellyfinUsername",
            "username",
            "recoveryLinkExpirationDate",
        ],
    )
    .await?;
    out.insert(
        String::from("displayName"),
        Value::from(account.username.as_str()),
    );
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_never_leaves() {
        let section = serde_json::json!({"ip": "silo", "apiKey": "sa_secret"});
        let empty = serde_json::json!({"ip": "silo", "apiKey": ""});
        let shown = section.as_object().map(masked);
        assert_eq!(
            shown.as_ref().and_then(|s| s.get("apiKey")),
            Some(&Value::from(MASK)),
            "a saved key is masked"
        );
        assert_eq!(
            shown.as_ref().and_then(|s| s.get("ip")),
            Some(&Value::from("silo")),
            "the rest is as saved"
        );
        assert_eq!(
            empty
                .as_object()
                .map(masked)
                .as_ref()
                .and_then(|s| s.get("apiKey")),
            Some(&Value::from("")),
            "no key stays empty"
        );
    }
}
