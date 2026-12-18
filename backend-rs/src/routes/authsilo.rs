//! `POST /auth/silo`: sign in with a Silo account, and the first-run setup
//! it doubles as, the way `POST /auth/jellyfin` does for Jellyfin.
//!
//! Silo's native API is used throughout (`crate::silo`). The password goes
//! to `POST /api/v2/auth/login`. Foreseerr reads the account's profiles
//! with the login session it opens (and at setup mints the server API key
//! with it), then keeps it for the user (`crate::silosession`): approving
//! the Foreseerr Player's sign-in and marking titles watched need the
//! account's own session. A sign-in that ends without a Foreseerr user
//! signs the session out again.
//!
//! A Foreseerr user is linked to a Silo account by `siloUserId`, and acts
//! for the account's primary household profile (`siloProfileId`), where
//! Silo keeps watch state.

use std::ops::ControlFlow;

use axum::http::Method;
use serde_json::{Map, Value};

use super::authcommon::{
    default_permissions, error_body, finish, hostname_of, js_int, media_server_type, signed_in,
    start_jobs, update_user, user_count, Entity, Native, NewUser, Step, NOT_CONFIGURED, SILO,
    USER_SILO,
};
use super::{Outcome, Ready, Table, ADMIN};
use crate::db::Bind;
use crate::settings::public::truthy;
use crate::silo::{primary_profile, Account, Profile, Silo, SiloError, TokenPair};

/// This module's routes.
pub(super) const ROUTES: &Table = &[("/api/v1/auth/silo", Method::POST, silo)];

/// The label of the API key Foreseerr mints at setup.
const KEY_LABEL: &str = "Foreseerr";

const INVALID_URL: &str = "INVALID_URL";
const INVALID_CREDENTIALS: &str = "INVALID_CREDENTIALS";
const INVALID_AUTH_TOKEN: &str = "INVALID_AUTH_TOKEN";
const NOT_ADMIN: &str = "NOT_ADMIN";
const CONNECTION_ERROR: &str = "CONNECTION_ERROR";
const RATE_LIMITED: &str = "RATE_LIMITED";
const PASSWORD_CHANGE_REQUIRED: &str = "PASSWORD_CHANGE_REQUIRED";

/// The validated `/auth/silo` body.
#[derive(Debug, Clone, Default)]
struct LoginBody {
    username: String,
    password: String,
    hostname: Option<String>,
    email: Option<String>,
    port: Option<Value>,
    url_base: Option<Value>,
    use_ssl: Option<Value>,
}

/// The body as the spec lets it through.
fn login_body(ctx: &Ready<'_>) -> Result<LoginBody, String> {
    let Some(Value::Object(body)) = &ctx.body else {
        return Err(String::from("a body that isn't an object"));
    };
    let string = |key: &str| match body.get(key) {
        Some(Value::String(s)) => Ok(Some(s.clone())),
        None => Ok(None),
        Some(_) => Err(format!("{key} isn't a string")),
    };
    let port = match body.get("port") {
        None => None,
        Some(v @ Value::Number(n)) if n.is_i64() => Some(v.clone()),
        Some(v @ Value::String(_)) => Some(v.clone()),
        Some(_) => return Err(String::from("an unusual port")),
    };
    let use_ssl = match body.get("useSsl") {
        None => None,
        Some(v @ Value::Bool(_)) => Some(v.clone()),
        Some(_) => return Err(String::from("an unusual useSsl")),
    };
    Ok(LoginBody {
        username: string("username")?.unwrap_or_default(),
        password: string("password")?.unwrap_or_default(),
        hostname: string("hostname")?,
        email: string("email")?,
        port,
        url_base: string("urlBase")?.map(Value::from),
        use_ssl,
    })
}

fn silo<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move { finish(login_route(ctx).await) })
}

/// What a failed Silo sign-in answers.
fn refused(ctx: &Ready<'_>, e: &SiloError) -> Outcome {
    tracing::warn!("Silo sign-in failed: {e}");
    match e {
        SiloError::Unreachable(_) => ctx.error(502, INVALID_URL),
        SiloError::Problem(p) => match p.status {
            401 => ctx.error(401, INVALID_CREDENTIALS),
            403 => ctx.error(403, INVALID_CREDENTIALS),
            429 => ctx.error(429, RATE_LIMITED),
            // No `/api/v2` here: not a Silo server, or the wrong URL base.
            404 | 405 => ctx.error(404, INVALID_URL),
            _ => ctx.error(502, CONNECTION_ERROR),
        },
        SiloError::Unexpected(_) => ctx.error(502, CONNECTION_ERROR),
    }
}

/// `POST /auth/silo`.
async fn login_route(ctx: &Ready<'_>) -> Step {
    ctx.no_query()?;
    let body = login_body(ctx)?;
    let server_type = media_server_type(ctx)?;
    if server_type != NOT_CONFIGURED
        && (ctx.settings.get("/main/mediaServerLogin") == Some(&Value::Bool(false))
            || server_type != SILO)
    {
        return Ok(error_body(ctx, 500, "Silo login is disabled"));
    }
    let ip_configured = ctx
        .settings
        .get("/silo/ip")
        .and_then(Value::as_str)
        .is_some_and(|ip| !ip.is_empty());
    let hostname_given = body.hostname.as_deref().is_some_and(|h| !h.is_empty());
    if body.username.is_empty() {
        return Ok(error_body(ctx, 500, "You must provide an username"));
    } else if ip_configured && hostname_given {
        return Ok(error_body(ctx, 500, "Silo hostname already configured"));
    } else if !ip_configured && !hostname_given {
        return Ok(error_body(ctx, 500, "No hostname provided."));
    }
    let base = if ip_configured {
        crate::silo::hostname(&ctx.settings)
    } else {
        let url_base = body
            .url_base
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_owned();
        hostname_of(
            body.use_ssl.as_ref(),
            body.hostname.clone().map(Value::from).as_ref(),
            body.port.as_ref(),
            Some(&Value::from(url_base)),
        )
    };
    let server = Silo::new(ctx.state.outbound.clone(), &base, None);
    let tokens = match server.login(&body.username, &body.password).await {
        Ok(tokens) => tokens,
        Err(e) => return Ok(refused(ctx, &e)),
    };
    let session = server.with_token(&tokens.access_token);
    let flow = Flow {
        ctx,
        body: &body,
        tokens: &tokens,
        server: &server,
        session: &session,
        server_type,
        signed_in: std::sync::OnceLock::new(),
    };
    let outcome = flow.run().await;
    let kept = match flow.signed_in.get().copied() {
        // Settings as they are now: setup has just saved the server.
        Some(id) => match super::procstate::settings(ctx.state).await {
            Ok(settings) => crate::silosession::keep(ctx.state, &settings, id, &tokens)
                .await
                .map_err(|e| format!("{e:?}")),
            Err(e) => Err(format!("{e:#}")),
        },
        None => Err(String::from("no Foreseerr user signed in")),
    };
    if let Err(why) = kept {
        if flow.signed_in.get().is_some() {
            tracing::warn!("Keeping the Silo session failed: {why}");
        }
        if let Err(e) = session.logout().await {
            tracing::debug!("Signing the Silo session out failed: {e}");
        }
    }
    outcome
}

/// The id of the user linked to a Silo account.
async fn linked_user(ctx: &Ready<'_>, silo_user_id: &str) -> anyhow::Result<Option<i64>> {
    Ok(ctx
        .state
        .db
        .rows(
            r#"SELECT CAST("id" AS BIGINT) AS "id" FROM "user" WHERE "siloUserId" = ?1 ORDER BY "id" ASC LIMIT 1"#,
            &[Bind::Text(silo_user_id.to_owned())],
        )
        .await?
        .first()
        .and_then(|r| r.get("id"))
        .and_then(Value::as_i64))
}

/// Everything after a successful Silo sign-in.
struct Flow<'r, 'a> {
    ctx: &'r Ready<'a>,
    body: &'r LoginBody,
    tokens: &'r TokenPair,
    /// The server, without a credential.
    server: &'r Silo,
    /// The server, as the signed-in account.
    session: &'r Silo,
    server_type: i64,
    /// The Foreseerr user the sign-in ended as.
    signed_in: std::sync::OnceLock<i64>,
}

impl Flow<'_, '_> {
    const fn account(&self) -> &Account {
        &self.tokens.user
    }

    async fn run(&self) -> Step {
        let ctx = self.ctx;
        let db = &ctx.state.db;
        let db_err = |e: anyhow::Error| format!("database: {e:#}");
        if self.account().password_change_required {
            return Ok(ctx.error(403, PASSWORD_CHANGE_REQUIRED));
        }
        let profiles = match self.session.own_profiles().await {
            Ok(profiles) => Some(profiles),
            Err(e) => {
                tracing::warn!("Reading the Silo account's profiles failed: {e}");
                None
            }
        };
        let profile = profiles.as_deref().and_then(primary_profile).cloned();
        let linked = linked_user(ctx, &self.account().id).await.map_err(db_err)?;
        let missing_admin = linked.is_none() && user_count(db).await.map_err(db_err)? == 0;
        let id = if missing_admin || self.server_type == NOT_CONFIGURED {
            match self.setup(missing_admin, profile.as_ref()).await? {
                Ok(id) => id,
                Err(outcome) => return Ok(outcome),
            }
        } else if let Some(id) = linked {
            tracing::info!("Found matching Silo user; updating user with Silo");
            if let Err(e) = self.refresh(id, profiles.as_deref()).await {
                return Ok(ctx.error(500, &format!("{e:#}")));
            }
            id
        } else if !truthy(ctx.settings.get("/main/newPlexLogin")) {
            tracing::warn!(
                "Failed sign-in attempt by unimported Silo user with access to the media server"
            );
            return Ok(ctx.error(403, "Access denied."));
        } else {
            match self.create(profile.as_ref()).await? {
                Ok(id) => id,
                Err(outcome) => return Ok(outcome),
            }
        };
        let Some(entity) = Entity::find(db, id).await.map_err(db_err)?? else {
            return Ok(ctx.error(500, "Something went wrong."));
        };
        let outcome = signed_in(ctx, id, &entity.public_json()).await;
        if self.signed_in.set(id).is_err() {
            tracing::debug!("A Silo sign-in finished twice");
        }
        Ok(outcome)
    }

    /// The email a new user gets: the one typed in, else the account's,
    /// else its name.
    fn email(&self) -> String {
        let account = self.account();
        [self.body.email.as_deref(), Some(account.email.as_str())]
            .into_iter()
            .flatten()
            .find(|e| !e.is_empty())
            .unwrap_or(account.username.as_str())
            .to_owned()
    }

    /// The first sign-in: the Silo administrator becomes (or replaces)
    /// user 1, an API key is minted, and the server is saved to settings.
    async fn setup(
        &self,
        missing_admin: bool,
        profile: Option<&Profile>,
    ) -> Result<Result<i64, Outcome>, String> {
        let ctx = self.ctx;
        let account = self.account();
        if !account.is_admin() {
            tracing::warn!(
                "Silo setup refused: {} isn't an administrator",
                account.username
            );
            return Ok(Err(ctx.error(403, NOT_ADMIN)));
        }
        // The key first: nothing is written when Silo won't make one.
        let key = match self.session.create_api_key(KEY_LABEL).await {
            Ok(key) => key,
            Err(e) => {
                tracing::error!("Creating the Silo API key failed: {e}");
                let status = if matches!(e, SiloError::Unreachable(_)) {
                    502
                } else {
                    e.status().unwrap_or(502)
                };
                return Ok(Err(ctx.error(status, INVALID_AUTH_TOKEN)));
            }
        };
        let identity = match self.server.identity().await {
            Ok(identity) => identity,
            Err(e) => {
                tracing::error!("Reading the Silo server identity failed: {e}");
                return Ok(Err(ctx.error(502, CONNECTION_ERROR)));
            }
        };
        let name = self
            .server
            .server_name()
            .await
            .unwrap_or_else(|_| String::from("Silo"));
        let email = self.email();
        let id = if missing_admin {
            tracing::info!("Sign-in attempt from Silo user with access to the media server; creating initial admin user for Foreseerr");
            let inserted = NewUser {
                id: Some(1),
                email: Some(email.clone()),
                permissions: ADMIN,
                user_type: USER_SILO,
                avatar: crate::typeorm::gravatar_url(&email),
                silo_user_id: Some(account.id.clone()),
                silo_profile_id: profile.map(|p| p.id.clone()),
                silo_username: Some(account.username.clone()),
                ..NewUser::default()
            }
            .insert(&ctx.state.db)
            .await;
            match inserted {
                Ok(_) => 1,
                Err(e) => return Ok(Err(ctx.error(500, &format!("{e:#}")))),
            }
        } else {
            tracing::info!("Sign-in attempt from Silo user with access to the media server; editing admin user for Foreseerr");
            let sets = vec![
                ("email", Bind::Text(email.to_lowercase())),
                ("siloUserId", Bind::Text(account.id.clone())),
                (
                    "siloProfileId",
                    Bind::OptText(profile.map(|p| p.id.clone())),
                ),
                ("siloUsername", Bind::Text(account.username.clone())),
                ("permissions", Bind::Int(ADMIN)),
                ("userType", Bind::Int(USER_SILO)),
            ];
            if let Err(e) = update_user(&ctx.state.db, 1, sets).await {
                return Ok(Err(ctx.error(500, &format!("{e:#}"))));
            }
            1
        };
        let body = self.body;
        let saved = ctx
            .mutate_settings(|doc| {
                let Some(main) = doc.get_mut("main").and_then(Value::as_object_mut) else {
                    return ControlFlow::Break(());
                };
                main.insert(String::from("mediaServerType"), Value::from(SILO));
                let Some(silo) = doc.get_mut("silo").and_then(Value::as_object_mut) else {
                    return ControlFlow::Break(());
                };
                silo.insert(String::from("name"), Value::from(name.as_str()));
                silo.insert(
                    String::from("serverId"),
                    Value::from(identity.server_id.as_str()),
                );
                if let Some(hostname) = body.hostname.as_ref().filter(|h| !h.is_empty()) {
                    silo.insert(String::from("ip"), Value::from(hostname.as_str()));
                    let port = body
                        .port
                        .as_ref()
                        .and_then(|p| js_int(p).or_else(|| p.as_str()?.trim().parse().ok()))
                        .unwrap_or(8090);
                    silo.insert(String::from("port"), Value::from(port));
                    silo.insert(
                        String::from("urlBase"),
                        body.url_base.clone().unwrap_or_else(|| Value::from("")),
                    );
                    silo.insert(
                        String::from("useSsl"),
                        body.use_ssl.clone().unwrap_or(Value::Bool(false)),
                    );
                }
                silo.insert(String::from("apiKey"), Value::from(key.key.as_str()));
                ControlFlow::Continue(())
            })
            .await;
        match saved {
            Ok(ControlFlow::Continue(())) => {}
            Ok(ControlFlow::Break(())) => {
                return Ok(Err(
                    ctx.error(500, "settings.main or settings.silo isn't an object")
                ));
            }
            Err(e) => return Ok(Err(ctx.error(500, &format!("{e:#}")))),
        }
        start_jobs(ctx).await;
        Ok(Ok(id))
    }

    /// A known user: the account name and profile are brought up to date.
    /// A profile the user was linked to stays while it still exists.
    async fn refresh(&self, id: i64, profiles: Option<&[Profile]>) -> anyhow::Result<()> {
        let ctx = self.ctx;
        let db = &ctx.state.db;
        let account = self.account();
        let mut sets = vec![("siloUsername", Bind::Text(account.username.clone()))];
        let stored = db
            .rows(
                r#"SELECT "siloProfileId" FROM "user" WHERE "id" = ?1"#,
                &[Bind::Int(id)],
            )
            .await?
            .first()
            .and_then(|r| r.get("siloProfileId"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        // Profiles that couldn't be read leave the link as it is.
        if let Some(profiles) = profiles {
            let kept = stored
                .as_ref()
                .is_some_and(|stored| profiles.iter().any(|p| p.id == *stored));
            if !kept {
                sets.push((
                    "siloProfileId",
                    Bind::OptText(primary_profile(profiles).map(|p| p.id.clone())),
                ));
            }
        }
        update_user(db, id, sets).await.map(drop)
    }

    /// `newPlexLogin`: a new user for the Silo account, with the password
    /// as a local one too, as the Jellyfin sign-in does.
    async fn create(&self, profile: Option<&Profile>) -> Result<Result<i64, Outcome>, String> {
        let ctx = self.ctx;
        let account = self.account();
        let permissions = default_permissions(ctx)?;
        tracing::info!(
            "Sign-in attempt from Silo user with access to the media server; creating new Foreseerr user"
        );
        let password = if self.body.password.is_empty() {
            None
        } else {
            match super::authcommon::hash_password(self.body.password.clone()).await {
                Ok(hash) => Some(hash),
                Err(why) => return Ok(Err(ctx.error(500, &why))),
            }
        };
        let email = self.email();
        let inserted = NewUser {
            email: Some(email.clone()),
            permissions,
            user_type: USER_SILO,
            avatar: crate::typeorm::gravatar_url(&email),
            password,
            silo_user_id: Some(account.id.clone()),
            silo_profile_id: profile.map(|p| p.id.clone()),
            silo_username: Some(account.username.clone()),
            ..NewUser::default()
        }
        .insert(&ctx.state.db)
        .await;
        Ok(match inserted {
            Ok(entity) => entity
                .get("id")
                .and_then(Value::as_i64)
                .ok_or_else(|| ctx.error(500, "Something went wrong.")),
            Err(e) => Err(ctx.error(500, &format!("{e:#}"))),
        })
    }
}

/// The JSON a Silo account is listed with for import: the shape
/// `GET /settings/jellyfin/users` uses.
pub(super) fn import_entry(user: &crate::silo::AdminUser) -> Value {
    let mut entry = Map::new();
    entry.insert(
        String::from("username"),
        Value::from(user.username.as_str()),
    );
    entry.insert(String::from("id"), Value::from(user.id.as_str()));
    let email = if user.email.is_empty() {
        user.username.as_str()
    } else {
        user.email.as_str()
    };
    entry.insert(String::from("email"), Value::from(email));
    entry.insert(
        String::from("thumb"),
        Value::from(crate::typeorm::gravatar_url(email)),
    );
    Value::Object(entry)
}

#[cfg(test)]
mod tests {
    use anyhow::Context as _;

    use super::*;

    #[test]
    fn lists_accounts_for_import() -> anyhow::Result<()> {
        #[derive(serde::Deserialize)]
        struct Page {
            items: Vec<crate::silo::AdminUser>,
        }
        let page: Page = serde_json::from_str(&crate::silo::tests::fixture("admin_users"))?;
        let entries: Vec<Value> = page.items.iter().map(import_entry).collect();
        let first = entries.first().context("an account")?;
        assert_eq!(
            [first.get("id"), first.get("username"), first.get("email")],
            [
                Some(&Value::from("1")),
                Some(&Value::from("admin")),
                Some(&Value::from("admin@example.invalid"))
            ],
            "the account as the import list shows it"
        );
        let no_email = crate::silo::AdminUser {
            id: String::from("9"),
            username: String::from("kid"),
            email: String::new(),
            role: String::from("user"),
            enabled: true,
        };
        assert_eq!(
            import_entry(&no_email).get("email"),
            Some(&Value::from("kid")),
            "without an email the username stands in"
        );
        Ok(())
    }
}
