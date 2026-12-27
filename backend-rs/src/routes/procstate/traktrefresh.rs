//! `refreshUserTraktTokens(userId, callerTokens)` (`server/lib/trakt.ts`)
//! behind `POST /internal/trakt/refresh`.
//!
//! One refresh per user at a time,
//! callers queued behind it reuse the new pair, a rejected refresh token
//! clears the link. Linking and unlinking don't take the lock, so the row is
//! only written while it still holds the pair the refresh started from.

use std::sync::LazyLock;
use std::time::Duration;

use serde_json::{Map, Value};

use super::synccache::{self, Provider};
use super::KeyLock;
use crate::db::Bind;
use crate::standalone::internal::Answer;
use crate::state::AppState;
use crate::trakt::TraktClient;

const TOKEN_URL: &str = "https://api.trakt.tv/oauth/token";
const RAW_TIMEOUT: Duration = Duration::from_secs(15);
const RAW_USER_AGENT: &str = "axios/1.18.0";
/// `TraktReconnectRequiredError`'s default message.
const RECONNECT: &str = "Trakt authorization expired; reconnect your account";
/// Why an action stops when the user linked another account while it ran.
const ACCOUNT_CHANGED: &str = "The linked Trakt account changed meanwhile; try again";

/// `traktRefreshLock`.
static LOCKS: LazyLock<KeyLock> = LazyLock::new(KeyLock::default);

/// A thrown error: its `name` and `message`.
type Thrown = (String, String);

fn thrown(name: &str, message: &str) -> Thrown {
    (name.to_owned(), message.to_owned())
}

/// The route: `{ tokens }`, or `{ error: { name, message } }` (always 200).
pub async fn answer(state: &AppState, body: Option<&Value>) -> Answer {
    let user_id = crate::jsval::number_of(body.and_then(|b| b.get("userId")));
    let caller = body.and_then(|b| b.get("tokens"));
    let account = body
        .and_then(|b| b.get("account"))
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty());
    let mut out = Map::new();
    match refresh(state, TOKEN_URL, user_id, caller, account).await {
        Ok(tokens) => {
            out.insert(String::from("tokens"), Value::Object(tokens));
        }
        Err((name, message)) => {
            out.insert(String::from("error"), super::error_object(&name, &message));
        }
    }
    Answer::json(200, Value::Object(out))
}

/// The stored link: the settings row and its token state.
struct Latest {
    settings_id: i64,
    access: String,
    refresh: String,
    expires_at: f64,
    /// `traktUserId`: which Trakt account the pair is for, unless it was
    /// linked before that was stored.
    account: Option<String>,
}

/// `getUserTraktSettings(userId)` and `tokenStateFromSettings`.
async fn stored(state: &AppState, user_id: i64) -> Result<Option<Latest>, Thrown> {
    let rows = state
        .db
        .rows(
            r#"SELECT CAST("settings"."id" AS BIGINT) AS "id",
                      "settings"."traktAccessToken" AS "access",
                      "settings"."traktRefreshToken" AS "refresh",
                      CAST("settings"."traktTokenExpiresAt" AS TEXT) AS "expires",
                      "settings"."traktUserId" AS "traktUserId"
               FROM "user_settings" "settings"
               LEFT JOIN "user" "user" ON "user"."id" = "settings"."userId"
               WHERE "user"."id" = ?1"#,
            &[Bind::Int(user_id)],
        )
        .await
        .map_err(|e| thrown("DatabaseError", &crate::db::failure_message(&e)))?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    let text = |key: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let (Some(access), Some(refresh)) = (text("access"), text("refresh")) else {
        return Ok(None);
    };
    let expires_at = text("expires").map_or(0.0, |t| crate::jsval::number_of_str(&t));
    Ok(Some(Latest {
        settings_id: row.get("id").and_then(Value::as_i64).unwrap_or(0),
        access,
        refresh,
        expires_at,
        account: text("traktUserId"),
    }))
}

/// The stored pair for a caller that holds another one: a refresh or a new
/// link replaced it. Never another account's, which would send the rest of
/// the caller's work there.
fn replaced(latest: Option<Latest>, account: Option<&str>) -> Result<Map<String, Value>, Thrown> {
    let Some(latest) = latest else {
        return Err(thrown("TraktReconnectRequiredError", RECONNECT));
    };
    if latest.account.as_deref() != account {
        return Err(thrown("TraktAccountChangedError", ACCOUNT_CHANGED));
    }
    Ok(token_state(
        Some(Value::from(latest.access)),
        Some(Value::from(latest.refresh)),
        latest.expires_at,
    ))
}

fn token_state(
    access: Option<Value>,
    refresh: Option<Value>,
    expires_at: f64,
) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(access) = access {
        out.insert(String::from("accessToken"), access);
    }
    if let Some(refresh) = refresh {
        out.insert(String::from("refreshToken"), refresh);
    }
    out.insert(String::from("expiresAt"), crate::jsnum::json(expires_at));
    out
}

/// `refreshUserTraktTokens`, for a caller working on `account`.
async fn refresh(
    state: &AppState,
    token_url: &str,
    user_id: f64,
    caller: Option<&Value>,
    account: Option<&str>,
) -> Result<Map<String, Value>, Thrown> {
    let Ok(id) = format!("{user_id}").parse::<i64>() else {
        return Err(thrown("TraktReconnectRequiredError", RECONNECT));
    };
    let _guard = LOCKS.acquire(id).await;
    let Some(latest) = stored(state, id).await? else {
        return Err(thrown("TraktReconnectRequiredError", RECONNECT));
    };
    let Some(caller) = caller.filter(|c| !c.is_null()) else {
        return Err(thrown("Error", "No Trakt tokens were given."));
    };
    let same = |key: &str, stored: &str| caller.get(key).and_then(Value::as_str) == Some(stored);
    if !same("accessToken", &latest.access) || !same("refreshToken", &latest.refresh) {
        return replaced(Some(latest), account);
    }
    let settings = super::settings(state)
        .await
        .map_err(|e| thrown("Error", &format!("{e:#}")))?;
    let client_id = crate::jsval::trim(settings.str("/trakt/clientId")).to_owned();
    let client_secret = crate::jsval::trim(settings.str("/trakt/clientSecret")).to_owned();
    if client_id.is_empty() {
        return Err(thrown(
            "TraktNotConfiguredError",
            "Trakt application credentials are not configured",
        ));
    }
    let posted = post_refresh(
        state,
        token_url,
        (&client_id, &client_secret),
        &latest.refresh,
    );
    let payload = match posted.await? {
        Refreshed::Payload(payload) => payload,
        Refreshed::Rejected(status) => {
            tracing::warn!(
                "Trakt refresh token rejected; account must reconnect (user {user_id}, status {status})"
            );
            if clear_credentials(state, &latest, id).await? {
                return Err(thrown("TraktReconnectRequiredError", RECONNECT));
            }
            return replaced(stored(state, id).await?, account);
        }
    };
    let applied = apply_tokens(&payload, &latest);
    let mut writes: Vec<(&str, Value)> = Vec::new();
    if let Some(access) = &applied.access {
        writes.push(("traktAccessToken", access.clone()));
    }
    if let Some(refresh) = &applied.refresh {
        writes.push(("traktRefreshToken", refresh.clone()));
    }
    writes.push((
        "traktTokenExpiresAt",
        Value::from(crate::jsnum::to_string(applied.expires_at)),
    ));
    if latest.account.is_none() {
        let client = TraktClient::with_tokens(
            state.outbound.clone(),
            client_id,
            applied.client_access.clone(),
            applied.client_refresh.clone(),
            applied.expires_at,
        );
        match client.user_profile().await {
            Ok((username, trakt_id)) => {
                writes.push(("traktUserId", Value::from(trakt_id)));
                writes.push(("traktUsername", Value::from(username)));
            }
            Err(e) => tracing::warn!(
                "Failed to backfill Trakt user identity during refresh (user {user_id}): {}",
                e.message()
            ),
        }
    }
    if !save(state, &latest, &writes).await? {
        return replaced(stored(state, id).await?, account);
    }
    Ok(token_state(
        applied.access,
        applied.refresh,
        applied.expires_at,
    ))
}

enum Refreshed {
    Payload(Value),
    Rejected(u16),
}

/// `refreshAccessToken()` without a callback: the `rawAxios` POST.
async fn post_refresh(
    state: &AppState,
    token_url: &str,
    (client_id, client_secret): (&str, &str),
    refresh_token: &str,
) -> Result<Refreshed, Thrown> {
    let mut body = Map::new();
    body.insert(String::from("refresh_token"), Value::from(refresh_token));
    body.insert(String::from("client_id"), Value::from(client_id));
    crate::trakt::insert_secret(&mut body, client_secret);
    body.insert(
        String::from("redirect_uri"),
        Value::from("urn:ietf:wg:oauth:2.0:oob"),
    );
    body.insert(String::from("grant_type"), Value::from("refresh_token"));
    let res = state
        .outbound
        .post(token_url)
        .timeout(RAW_TIMEOUT)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "application/json")
        .header("trakt-api-version", "2")
        .header("trakt-api-key", client_id)
        .header(reqwest::header::USER_AGENT, RAW_USER_AGENT)
        .body(Value::Object(body).to_string())
        .send()
        .await
        .map_err(|e| thrown("RequestError", &crate::outbound::describe(&e)))?;
    let status = res.status().as_u16();
    if status == 400 || status == 401 {
        return Ok(Refreshed::Rejected(status));
    }
    if !(200..300).contains(&status) {
        return Err(thrown(
            "Error",
            &format!("Trakt token refresh failed with status {status}"),
        ));
    }
    let text = res
        .text()
        .await
        .map_err(|e| thrown("RequestError", &crate::outbound::describe(&e)))?;
    Ok(Refreshed::Payload(
        serde_json::from_str::<Value>(&text).map_or(Value::String(text), crate::tmdb::js_numbers),
    ))
}

/// What `applyTokens(payload)` leaves: the raw `access_token` and
/// `refresh_token` it returns, the client's pair and `expiresAt`.
#[derive(Debug, Clone, PartialEq)]
struct Applied {
    access: Option<Value>,
    refresh: Option<Value>,
    client_access: String,
    client_refresh: String,
    expires_at: f64,
}

fn apply_tokens(payload: &Value, latest: &Latest) -> Applied {
    apply_tokens_at(payload, latest, crate::clock::now_millis())
}

fn apply_tokens_at(payload: &Value, latest: &Latest, now_ms: i64) -> Applied {
    let truthy = |key: &str| {
        payload
            .get(key)
            .filter(|v| crate::settings::public::truthy(Some(v)))
    };
    let or_number = |key: &str| truthy(key).map_or(0.0, |v| crate::jsval::number_of(Some(v)));
    let expires_in = or_number("expires_in");
    // `if (expiresIn)`: zero and NaN keep the old expiry.
    let expires_at = if expires_in.abs() > 0.0 {
        let created = or_number("created_at");
        let base = if created.is_finite() && created > 0.0 {
            created
        } else {
            (crate::jsnum::from_i64(now_ms) / 1000.0).floor()
        };
        base + expires_in
    } else {
        latest.expires_at
    };
    let text = |v: Option<&Value>, fallback: &str| {
        v.map_or_else(
            || fallback.to_owned(),
            |v| crate::media::js_string(Some(v)).into_owned(),
        )
    };
    Applied {
        access: payload.get("access_token").cloned(),
        refresh: payload.get("refresh_token").cloned(),
        client_access: text(truthy("access_token"), &latest.access),
        client_refresh: text(truthy("refresh_token"), &latest.refresh),
        expires_at,
    }
}

/// `getRepository(UserSettings).save(latestSettings)` for the columns the
/// refresh set, while the row still holds the pair it read. Whether it did.
async fn save(state: &AppState, read: &Latest, writes: &[(&str, Value)]) -> Result<bool, Thrown> {
    let mut sets = Vec::with_capacity(writes.len());
    let mut binds = Vec::with_capacity(writes.len() + 3);
    for (column, value) in writes {
        if value.is_null() {
            sets.push(format!("\"{column}\" = NULL"));
            continue;
        }
        binds.push(Bind::Text(
            crate::media::js_string(Some(value)).into_owned(),
        ));
        let n = binds.len();
        if *column == "traktTokenExpiresAt" && state.db.is_postgres() {
            sets.push(format!("\"{column}\" = CAST(?{n} AS BIGINT)"));
        } else {
            sets.push(format!("\"{column}\" = ?{n}"));
        }
    }
    let n = binds.len();
    let sql = format!(
        r#"UPDATE "user_settings" SET {}
           WHERE "id" = ?{} AND "traktAccessToken" = ?{} AND "traktRefreshToken" = ?{}"#,
        sets.join(", "),
        n + 1,
        n + 2,
        n + 3
    );
    binds.extend([
        Bind::Int(read.settings_id),
        Bind::Text(read.access.clone()),
        Bind::Text(read.refresh.clone()),
    ]);
    state
        .db
        .execute(&sql, &binds)
        .await
        .map(|changed| changed > 0)
        .map_err(|e| thrown("DatabaseError", &crate::db::failure_message(&e)))
}

/// `clearUserTraktCredentials(settingsId, userId)`, while the row still
/// holds the rejected pair. Whether it did.
async fn clear_credentials(state: &AppState, read: &Latest, user_id: i64) -> Result<bool, Thrown> {
    let changed = state
        .db
        .execute(
            r#"UPDATE "user_settings" SET "traktAccessToken" = NULL, "traktRefreshToken" = NULL,
               "traktTokenExpiresAt" = NULL, "traktUsername" = NULL, "traktUserId" = NULL
               WHERE "id" = ?1 AND "traktAccessToken" = ?2 AND "traktRefreshToken" = ?3"#,
            &[
                Bind::Int(read.settings_id),
                Bind::Text(read.access.clone()),
                Bind::Text(read.refresh.clone()),
            ],
        )
        .await
        .map_err(|e| thrown("DatabaseError", &crate::db::failure_message(&e)))?;
    if changed > 0 {
        synccache::invalidate_user(user_id, Provider::Trakt);
    }
    Ok(changed > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn latest() -> Latest {
        Latest {
            settings_id: 1,
            access: String::from("old-a"),
            refresh: String::from("old-r"),
            expires_at: 100.0,
            account: Some(String::from("me")),
        }
    }

    #[test]
    fn applies_tokens_like_the_client() {
        let applied = apply_tokens_at(
            &json!({"access_token": "a", "refresh_token": "r", "expires_in": 7_776_000, "created_at": 1_700_000_000}),
            &latest(),
            0,
        );
        assert!(
            (applied.expires_at - 1_707_776_000.0).abs() < f64::EPSILON,
            "created_at + expires_in"
        );
        assert_eq!(applied.access, Some(json!("a")), "returned as sent");
        let applied = apply_tokens_at(&json!({"expires_in": 60}), &latest(), 5_000);
        assert!(
            (applied.expires_at - 65.0).abs() < f64::EPSILON,
            "now + expires_in"
        );
        assert_eq!(applied.access, None, "an absent token stays absent");
        assert_eq!(applied.client_access, "old-a", "the client keeps its token");
        let applied = apply_tokens_at(&json!({"expires_in": "soon"}), &latest(), 5_000);
        assert!(
            (applied.expires_at - 100.0).abs() < f64::EPSILON,
            "NaN keeps the old expiry"
        );
    }

    #[test]
    fn token_state_shape() {
        assert_eq!(
            Value::Object(token_state(Some(json!("a")), None, 12.0)),
            json!({"accessToken": "a", "expiresAt": 12}),
            "undefined keys dropped"
        );
    }

    use crate::dbtx::scratch;
    use crate::routes::testkit::Kit;
    use crate::simklapi::stub::Stub;

    /// User 7 linked to the account `me`, and what a refresh gives when
    /// Trakt answers `answer` after `meanwhile` ran on the database.
    async fn refresh_while(
        tag: &str,
        meanwhile: &'static str,
        answer: (u16, Value),
    ) -> anyhow::Result<(Result<Value, Thrown>, Value)> {
        let scratch = scratch::sqlite(tag).await?;
        let db = scratch.db.clone();
        scratch::run(
            &db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar") VALUES (7, 'trakt@example.test', '')"#,
                r#"INSERT INTO "user_settings" ("userId", "traktAccessToken", "traktRefreshToken", "traktTokenExpiresAt", "traktUserId")
                   VALUES (7, 'old-a', 'old-r', 100, 'me')"#,
            ],
        )
        .await?;
        let kit = Kit::new(tag, db.clone(), json!({}))?;
        std::fs::write(
            kit.state.env.config_dir.join("settings.json"),
            json!({"trakt": {"clientId": "app", "clientSecret": "secret"}}).to_string(),
        )?;
        let stub = {
            let db = db.clone();
            Stub::start(std::sync::Arc::new(move |_| {
                let db = db.clone();
                let answer = answer.clone();
                Box::pin(async move {
                    if !meanwhile.is_empty() {
                        db.execute(meanwhile, &[]).await.ok();
                    }
                    answer
                })
            }))
            .await?
        };
        let caller = json!({"accessToken": "old-a", "refreshToken": "old-r"});
        let refreshed = refresh(&kit.state, stub.base(), 7.0, Some(&caller), Some("me")).await;
        assert_eq!(stub.requests().len(), 1, "asked once");
        let rows = db
            .rows(
                r#"SELECT "traktAccessToken" AS "access", "traktUserId" AS "account" FROM "user_settings""#,
                &[],
            )
            .await?;
        let row = rows.into_iter().next().unwrap_or_default();
        Ok((
            refreshed.map(|tokens| tokens.get("accessToken").cloned().unwrap_or(Value::Null)),
            Value::Object(row),
        ))
    }

    fn renewed() -> (u16, Value) {
        (
            200,
            json!({"access_token": "new-a", "refresh_token": "new-r", "expires_in": 60}),
        )
    }

    const UNLINK: &str = r#"UPDATE "user_settings" SET "traktAccessToken" = NULL, "traktRefreshToken" = NULL,
        "traktTokenExpiresAt" = NULL, "traktUserId" = NULL"#;
    const RELINK_OTHER: &str = r#"UPDATE "user_settings" SET "traktAccessToken" = 'other-a',
        "traktRefreshToken" = 'other-r', "traktUserId" = 'other'"#;
    const RELINK_SAME: &str = r#"UPDATE "user_settings" SET "traktAccessToken" = 'again-a', "traktRefreshToken" = 'again-r'"#;

    #[tokio::test]
    async fn stores_a_refreshed_pair() -> anyhow::Result<()> {
        let (tokens, row) = refresh_while("trakt-plain", "", renewed()).await?;
        assert_eq!(tokens, Ok(json!("new-a")));
        assert_eq!(row, json!({"access": "new-a", "account": "me"}));
        let (tokens, row) = refresh_while("trakt-rejected", "", (401, json!({}))).await?;
        assert_eq!(
            tokens,
            Err(thrown("TraktReconnectRequiredError", RECONNECT))
        );
        assert_eq!(row, json!({"access": null, "account": null}), "cleared");
        Ok(())
    }

    #[tokio::test]
    async fn an_unlink_during_the_refresh_stays() -> anyhow::Result<()> {
        let (tokens, row) = refresh_while("trakt-unlink", UNLINK, renewed()).await?;
        assert_eq!(
            tokens,
            Err(thrown("TraktReconnectRequiredError", RECONNECT))
        );
        assert_eq!(row, json!({"access": null, "account": null}));
        Ok(())
    }

    #[tokio::test]
    async fn a_link_made_during_the_refresh_is_kept() -> anyhow::Result<()> {
        for (n, answer) in [renewed(), (400, json!({}))].into_iter().enumerate() {
            let (tokens, row) =
                refresh_while(&format!("trakt-other-{n}"), RELINK_OTHER, answer.clone()).await?;
            assert_eq!(
                tokens,
                Err(thrown("TraktAccountChangedError", ACCOUNT_CHANGED)),
                "the caller stops"
            );
            assert_eq!(row, json!({"access": "other-a", "account": "other"}));
            let (tokens, row) =
                refresh_while(&format!("trakt-same-{n}"), RELINK_SAME, answer).await?;
            assert_eq!(tokens, Ok(json!("again-a")), "the same account goes on");
            assert_eq!(row, json!({"access": "again-a", "account": "me"}));
        }
        Ok(())
    }

    #[test]
    fn a_pair_of_another_account_is_not_handed_out() {
        assert!(replaced(Some(latest()), Some("me")).is_ok(), "same account");
        assert_eq!(
            replaced(Some(latest()), Some("other")),
            Err(thrown("TraktAccountChangedError", ACCOUNT_CHANGED))
        );
    }
}
