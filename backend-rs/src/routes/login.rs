//! `POST /auth/local` and `POST /auth/logout`, with sessions stored the
//! way `express-session` and `connect-typeorm` store them.

use std::future::Future;
use std::pin::Pin;

use axum::http::{header, HeaderValue};
use serde_json::{Map, Value};

use super::{Outcome, Ready};
use crate::auth::{now_ms, session_id};
use crate::db::Bind;

type Native<'a> = Pin<Box<dyn Future<Output = Outcome> + Send + 'a>>;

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

/// `POST /auth/local`: a password sign-in that starts a new session.
pub(super) fn local<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.no_query());
        let Some(Value::Object(body)) = &ctx.body else {
            return Outcome::forward(String::from("a body that isn't an object"));
        };
        let (Some(Value::String(email)), Some(Value::String(password))) =
            (body.get("email"), body.get("password"))
        else {
            return Outcome::forward(String::from("email and password are the validator's"));
        };
        let mut error = Map::new();
        if !crate::settings::public::truthy(ctx.settings.get("/main/localLogin")) {
            error.insert(
                String::from("error"),
                Value::from("Password sign-in is disabled."),
            );
            return ctx.json_with(500, &Value::Object(error));
        }
        if email.is_empty() || password.is_empty() {
            error.insert(
                String::from("error"),
                Value::from("You must provide both an email address and a password."),
            );
            return ctx.json_with(500, &Value::Object(error));
        }
        // `email.toLowerCase()`: the same Unicode case mapping (final
        // sigma included) as Rust's.
        let account = try_db!(ctx.state.db.login_account(&email.to_lowercase()).await);
        let refused = || {
            super::authcommon::log_refused_sign_in(ctx, "using invalid Foreseerr password", email);
            ctx.error(403, "Access denied.")
        };
        let Some(account) = account else {
            return refused();
        };
        let Some(hash) = account.password.as_deref().filter(|h| !h.is_empty()) else {
            return refused();
        };
        if !hash.starts_with("$2") {
            return Outcome::forward(String::from("a password hash that isn't bcrypt"));
        }
        let matched = crate::typeorm::verify_password(password, hash.to_owned()).await;
        let Ok(matched) = matched else {
            return Outcome::forward(String::from("the stored hash couldn't be checked"));
        };
        if !matched {
            return refused();
        }
        // The session store may have been written: answer here.
        let cookie = match start_session(ctx, account.id).await {
            Ok(cookie) => cookie,
            Err(why) => {
                tracing::error!("password sign-in: {why}");
                return ctx.error(500, "Unable to authenticate.");
            }
        };
        let email = account.email.unwrap_or_default().to_lowercase();
        let mut out = Map::new();
        out.insert(String::from("id"), Value::from(account.id));
        out.insert(String::from("email"), Value::from(email.as_str()));
        out.insert(String::from("displayName"), Value::from(email.as_str()));
        out.insert(String::from("permissions"), Value::from(0));
        out.insert(
            String::from("requestCount"),
            Value::from(account.request_count),
        );
        out.insert(String::from("warnings"), Value::Array(Vec::new()));
        out.insert(
            String::from("plexId"),
            account.plex_id.map_or(Value::Null, Value::from),
        );
        let mut outcome = ctx.json(&Value::Object(out));
        if let Outcome::Done(res) = &mut outcome {
            if let Some(Ok(value)) = cookie.as_deref().map(HeaderValue::from_str) {
                res.headers_mut().append(header::SET_COOKIE, value);
            }
        }
        outcome
    })
}

/// `req.session.userId = user_id` and express-session's save: the
/// `Set-Cookie` value, `None` when the session already was the user's
/// (`src/runtime/session.rs`).
pub(super) async fn start_session(ctx: &Ready<'_>, user_id: i64) -> Result<Option<String>, String> {
    // A session the desktop restore made for this request is the one
    // express-session saves (`req.session` already carries it).
    let headers = crate::runtime::desktop::session_headers(ctx.req);
    crate::runtime::session::sign_in(ctx.state, &ctx.settings, &headers, user_id)
        .await
        .map(|saved| saved.cookie)
}

/// `POST /auth/logout`: soft-deletes the session; Jellyfin and Emby
/// installs also unregister the user's device first.
pub(super) fn logout<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        try_forward!(ctx.no_query());
        try_forward!(ctx.credential_present());
        crate::runtime::desktop::forget();
        let mut ok = Map::new();
        ok.insert(String::from("status"), Value::from("ok"));
        let headers = crate::runtime::desktop::session_headers(ctx.req);
        let Some(sid) = session_id(&headers, ctx.settings.session_secret()) else {
            return ctx.json(&Value::Object(ok));
        };
        // The login state is gone: failures are answered here from now on.
        let session = match ctx.state.db.session_user_id(&sid, now_ms()).await {
            Ok(session) => session,
            Err(e) => return logout_failed(ctx, &format!("database: {e:#}")),
        };
        let user_id = session.and_then(|s| s.user_id).filter(|id| *id != 0);
        if user_id.is_none() {
            return ctx.json(&Value::Object(ok));
        }
        let server_type = ctx
            .settings
            .get("/main/mediaServerType")
            .and_then(Value::as_i64);
        // The plugin's Jellyfin owns the device; Node leaves it alone there.
        let plugin = crate::runtime::active() && crate::runtime::plugin_mode();
        if let (Some(2 | 3), Some(user_id), false) = (server_type, user_id, plugin) {
            if let Err(why) = super::authjellyfin::forget_device(ctx, user_id).await {
                return logout_failed(ctx, &why);
            }
        }
        let destroyed = ctx
            .state
            .db
            .execute(
                r#"UPDATE "session" SET "destroyedAt" = CURRENT_TIMESTAMP WHERE "id" = ?1 AND "destroyedAt" IS NULL"#,
                &[Bind::Text(sid)],
            )
            .await;
        if let Err(e) = destroyed {
            tracing::error!("logout: database: {e:#}");
            return ctx.error(500, "Failed to destroy session.");
        }
        ctx.json(&Value::Object(ok))
    })
}

/// Logout's catch-all 500, once the login state has been forgotten.
fn logout_failed(ctx: &Ready<'_>, why: &str) -> Outcome {
    tracing::error!("logout: {why}");
    ctx.error(500, "Error during logout process.")
}

#[cfg(test)]
mod tests {
    use axum::http::Method;
    use serde_json::json;
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;
    use crate::routes::testkit::Kit;

    #[tokio::test]
    async fn refused_sign_ins_match_the_fail2ban_filter() -> anyhow::Result<()> {
        // `failregex` from docs/extending-seerr/fail2ban.mdx.
        let filter = regex::Regex::new(
            r#".*\[warn\]\[(API|Auth)\]\: Failed sign-in attempt.*"ip":"(?P<host>[0-9a-f.:]+)""#,
        )?;
        let scratch = crate::dbtx::scratch::sqlite("fail2ban").await?;
        crate::dbtx::scratch::run(
            &scratch.db,
            &[r#"INSERT INTO "user" ("email", "permissions", "avatar") VALUES ('plex@example.com', 2, '')"#],
        )
        .await?;
        let hash = crate::typeorm::hash_password(String::from("right"))
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        scratch
            .db
            .execute(
                r#"INSERT INTO "user" ("email", "permissions", "avatar", "password") VALUES ('local@example.com', 2, '', ?1)"#,
                &[Bind::Text(hash)],
            )
            .await?;
        let kit = Kit::new(
            "fail2ban",
            scratch.db.clone(),
            json!({"main": {"localLogin": true}}),
        )?;
        let (layer, written) = crate::logfile::capture();
        let _capturing =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
        for email in [
            "local@example.com",
            "plex@example.com",
            "nobody@example.com",
        ] {
            let (status, _) = kit
                .call(
                    local,
                    (Method::POST, "/api/v1/auth/local"),
                    None,
                    Some(json!({"email": email, "password": "wrong"})),
                )
                .await?;
            assert_eq!(status, 403, "{email} is refused");
            let hosts: Vec<String> = written
                .try_iter()
                .filter_map(|(_, line, _)| {
                    Some(filter.captures(&line)?.name("host")?.as_str().to_owned())
                })
                .collect();
            assert_eq!(hosts, ["192.0.2.7"], "{email}: one line with the address");
        }
        Ok(())
    }
}
