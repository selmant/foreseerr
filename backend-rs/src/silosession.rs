//! The Silo login sessions Foreseerr keeps for its users.
//!
//! A user's Silo sign-in (`POST /auth/silo`) opens a login session of their
//! account. Foreseerr keeps it, because some things only the account's own
//! login session may do: an API key, or an administrator acting as the
//! account, is refused. Foreseerr uses it to
//!
//! - approve the Foreseerr Player's device sign-in (`approveDeviceLogin`),
//!   so the player gets a login session of its own for the same account;
//! - mark titles watched or unwatched as the user's profile.
//!
//! Only the refresh token is stored, sealed with the vault
//! ([`crate::vault`]) and bound to the user's row, in `silo_session`. It is
//! never sent anywhere but Silo's refresh. Silo rotates it on every refresh,
//! so each use stores the new one. Access tokens live in this process only.
//! A session Silo no longer accepts (signed out, revoked, expired after 30
//! days unused) is forgotten, and the user signs in to Foreseerr again to
//! open a new one.

use std::sync::{LazyLock, Mutex};

use serde_json::Value;

use crate::auth::now_ms;
use crate::db::Bind;
use crate::routes::procstate::KeyLock;
use crate::settings::Settings;
use crate::silo::{Silo, SiloError, TokenPair};
use crate::state::AppState;
use crate::vault::{Purpose, Secret};

/// How long before an access token's expiry it is renewed.
const RENEW_BEFORE_MS: i64 = 120_000;

/// One refresh at a time per user: Silo rotates the refresh token.
static REFRESH_LOCK: LazyLock<KeyLock> = LazyLock::new(KeyLock::default);

/// Access tokens by user: token, expiry (ms) and account.
static ACCESS: Mutex<Vec<(i64, Cached)>> = Mutex::new(Vec::new());

#[derive(Clone)]
struct Cached {
    token: String,
    expires_at: i64,
    account_id: String,
}

/// Why a kept session can't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// None is kept, or Silo no longer accepts it: the user signs in to
    /// Foreseerr with Silo again.
    SignInRequired,
    /// Silo couldn't be asked (unreachable, rate limited, an unexpected
    /// answer); the session is kept.
    Unavailable(String),
    /// The database or the vault failed.
    Internal(String),
}

/// The vault context a user's sealed token is bound to.
fn context(user_id: i64) -> String {
    format!("silo-session:user:{user_id}")
}

fn vault(state: &AppState) -> Result<std::sync::Arc<crate::vault::Vault>, SessionError> {
    crate::vault::get(&state.env.config_dir).map_err(|e| SessionError::Internal(format!("{e:#}")))
}

fn cached(user_id: i64) -> Option<Cached> {
    let now = now_ms();
    crate::sync::lock(&ACCESS)
        .iter()
        .find(|(id, c)| *id == user_id && c.expires_at - RENEW_BEFORE_MS > now)
        .map(|(_, c)| c.clone())
}

fn cache(user_id: i64, entry: Option<Cached>) {
    let mut access = crate::sync::lock(&ACCESS);
    access.retain(|(id, _)| *id != user_id);
    if let Some(entry) = entry {
        access.push((user_id, entry));
    }
}

/// Keeps a fresh sign-in's session for `user_id`, replacing (and signing
/// out) the one kept before.
///
/// # Errors
///
/// When the vault or the database fails; the caller signs the new session
/// out then.
pub async fn keep(
    state: &AppState,
    settings: &Settings,
    user_id: i64,
    tokens: &TokenPair,
) -> Result<(), SessionError> {
    let _guard = REFRESH_LOCK.acquire(user_id).await;
    let earlier = stored(state, user_id).await?;
    let sealed = vault(state)?
        .seal(
            Purpose::SiloSession,
            &context(user_id),
            &Secret::new(tokens.refresh_token.clone()),
        )
        .map_err(|e| SessionError::Internal(format!("{e:#}")))?;
    state
        .db
        .execute(
            r#"INSERT INTO "silo_session" ("userId", "accountId", "refreshToken", "updatedAt") VALUES (?1, ?2, ?3, CURRENT_TIMESTAMP) ON CONFLICT ("userId") DO UPDATE SET "accountId" = excluded."accountId", "refreshToken" = excluded."refreshToken", "updatedAt" = CURRENT_TIMESTAMP"#,
            &[
                Bind::Int(user_id),
                Bind::Text(tokens.user.id.clone()),
                Bind::Text(sealed),
            ],
        )
        .await
        .map_err(|e| SessionError::Internal(format!("{e:#}")))?;
    cache(
        user_id,
        Some(Cached {
            token: tokens.access_token.clone(),
            expires_at: now_ms() + tokens.expires_in.saturating_mul(1000),
            account_id: tokens.user.id.clone(),
        }),
    );
    // The replaced session ends: one kept session per user.
    if let Some((_, refresh)) = earlier.filter(|(_, r)| r.expose() != tokens.refresh_token) {
        let server = Silo::new(
            state.outbound.clone(),
            &crate::silo::hostname(settings),
            None,
        );
        match server.refresh(refresh.expose()).await {
            Ok(old) => {
                if let Err(e) = server.with_token(&old.access_token).logout().await {
                    tracing::debug!("Signing the replaced Silo session out failed: {e}");
                }
            }
            Err(e) => tracing::debug!("The replaced Silo session was already gone: {e}"),
        }
    }
    Ok(())
}

/// The kept session's account and refresh token.
async fn stored(state: &AppState, user_id: i64) -> Result<Option<(String, Secret)>, SessionError> {
    let rows = state
        .db
        .rows(
            r#"SELECT "accountId", "refreshToken" FROM "silo_session" WHERE "userId" = ?1"#,
            &[Bind::Int(user_id)],
        )
        .await
        .map_err(|e| SessionError::Internal(format!("{e:#}")))?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let text = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or_default();
    match vault(state)?.open(
        Purpose::SiloSession,
        &context(user_id),
        text("refreshToken"),
    ) {
        Ok(refresh) => Ok(Some((text("accountId").to_owned(), refresh))),
        Err(e) => {
            // Another server key, or an altered row: unusable either way.
            tracing::warn!("A kept Silo session doesn't open ({e:#}); forgetting it");
            forget(state, user_id).await?;
            Ok(None)
        }
    }
}

/// Whether a session is kept for `user_id` (it may still turn out to be
/// gone at Silo).
///
/// # Errors
///
/// When the database fails.
pub async fn is_kept(state: &AppState, user_id: i64) -> Result<bool, SessionError> {
    if cached(user_id).is_some() {
        return Ok(true);
    }
    let rows = state
        .db
        .rows(
            r#"SELECT "userId" FROM "silo_session" WHERE "userId" = ?1"#,
            &[Bind::Int(user_id)],
        )
        .await
        .map_err(|e| SessionError::Internal(format!("{e:#}")))?;
    Ok(!rows.is_empty())
}

/// Forgets the kept session (not signing it out at Silo).
///
/// # Errors
///
/// When the database fails.
pub async fn forget(state: &AppState, user_id: i64) -> Result<(), SessionError> {
    cache(user_id, None);
    state
        .db
        .execute(
            r#"DELETE FROM "silo_session" WHERE "userId" = ?1"#,
            &[Bind::Int(user_id)],
        )
        .await
        .map(drop)
        .map_err(|e| SessionError::Internal(format!("{e:#}")))
}

/// The user's kept session, as a client acting as their account, with the
/// account id. Renews the access token when it is due.
///
/// # Errors
///
/// [`SessionError::SignInRequired`] when none is kept or Silo refused it.
pub async fn client(
    state: &AppState,
    settings: &Settings,
    user_id: i64,
) -> Result<(Silo, String), SessionError> {
    let server = Silo::new(
        state.outbound.clone(),
        &crate::silo::hostname(settings),
        None,
    );
    if let Some(hit) = cached(user_id) {
        return Ok((server.with_token(&hit.token), hit.account_id));
    }
    let _guard = REFRESH_LOCK.acquire(user_id).await;
    if let Some(hit) = cached(user_id) {
        return Ok((server.with_token(&hit.token), hit.account_id));
    }
    let Some((account_id, refresh)) = stored(state, user_id).await? else {
        return Err(SessionError::SignInRequired);
    };
    let renewed = match server.refresh(refresh.expose()).await {
        Ok(renewed) => renewed,
        Err(SiloError::Problem(p)) if p.status == 401 => {
            tracing::info!("Silo ended the session kept for user {user_id}; forgetting it");
            forget(state, user_id).await?;
            return Err(SessionError::SignInRequired);
        }
        Err(e) => return Err(SessionError::Unavailable(e.to_string())),
    };
    let sealed = vault(state)?
        .seal(
            Purpose::SiloSession,
            &context(user_id),
            &Secret::new(renewed.refresh_token.clone()),
        )
        .map_err(|e| SessionError::Internal(format!("{e:#}")))?;
    state
        .db
        .execute(
            r#"UPDATE "silo_session" SET "refreshToken" = ?1, "updatedAt" = CURRENT_TIMESTAMP WHERE "userId" = ?2"#,
            &[Bind::Text(sealed), Bind::Int(user_id)],
        )
        .await
        .map_err(|e| SessionError::Internal(format!("{e:#}")))?;
    cache(
        user_id,
        Some(Cached {
            token: renewed.access_token.clone(),
            expires_at: now_ms() + renewed.expires_in.saturating_mul(1000),
            account_id: account_id.clone(),
        }),
    );
    Ok((server.with_token(&renewed.access_token), account_id))
}

/// Drops the cached access token after Silo refused it, so the next use
/// refreshes.
pub fn refused(user_id: i64) {
    cache(user_id, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contexts_are_per_user() {
        assert_ne!(context(1), context(2), "a sealed token is bound to its row");
    }

    #[test]
    fn cache_expires_early() {
        cache(
            -7,
            Some(Cached {
                token: String::from("t"),
                expires_at: now_ms() + RENEW_BEFORE_MS - 1,
                account_id: String::from("2"),
            }),
        );
        assert!(cached(-7).is_none(), "renewed before it runs out");
        cache(
            -7,
            Some(Cached {
                token: String::from("t"),
                expires_at: now_ms() + 3_600_000,
                account_id: String::from("2"),
            }),
        );
        assert_eq!(cached(-7).map(|c| c.account_id), Some(String::from("2")));
        refused(-7);
        assert!(cached(-7).is_none(), "dropped after a refusal");
    }
}
