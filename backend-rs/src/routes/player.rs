//! Pairing for the native player (Moonfin in receiver mode).
//!
//! A signed-in user asks for a short-lived, single-use ticket and the page
//! hands it to the player in a link. `info` tells the player which Jellyfin
//! server and user the ticket is for, without spending it, so a player
//! already signed in as that user just switches to them. Otherwise it
//! spends the ticket at `redeem` for the user's linked Jellyfin session (the
//! token Foreseerr signed in with) and signs in with it. Player and
//! Foreseerr then share that Jellyfin session: removing it in Jellyfin signs
//! out both, and the user signs in to Foreseerr again.
//!
//! On Silo the player gets a session of its own instead (see `silo_pairing`
//! below): it opens Silo's device sign-in, and `redeem` approves that with
//! the login session Foreseerr keeps for the user. No token passes through
//! Foreseerr, and the player's session outlives Foreseerr's.
//!
//! Tickets live in process memory.

use std::sync::Mutex;
use std::time::Duration;

use axum::http::{header, HeaderValue, Method};
use base64::prelude::*;
use serde_json::{Map, Value};

use super::authcommon::{
    authorization, client_ip, client_version, current_type, finish, media_server_type, prop,
    random_bytes, settings_hostname, CallError, Jellyfin, Native, Step, JELLYFIN, SILO,
};
use super::{Outcome, Ready, Table};
use crate::auth::now_ms;
use crate::db::Bind;

/// This module's routes.
pub(super) const ROUTES: &Table = &[
    ("/api/v1/player/pair-tickets", Method::POST, issue),
    ("/api/v1/player/pair-tickets/info", Method::POST, info),
    ("/api/v1/player/pair-tickets/redeem", Method::POST, redeem),
];

const TICKET_LIFETIME_MS: i64 = 120_000;
const MAX_TICKETS: usize = 1024;
const MAX_REQUESTS_PER_WINDOW: u32 = 10;
const RATE_WINDOW_MS: i64 = 60_000;
const MAX_KEYS: usize = 4096;

/// Requests per key: key, count and window end, oldest first.
static REQUESTS: Mutex<Vec<(String, u32, i64)>> = Mutex::new(Vec::new());

/// Whether `key` may make another request in its rate window.
fn allow_request(key: &str) -> bool {
    allow_in(&mut crate::sync::lock(&REQUESTS), key, now_ms())
}

fn allow_in(requests: &mut Vec<(String, u32, i64)>, key: &str, now: i64) -> bool {
    if requests.len() >= MAX_KEYS {
        requests.retain(|(_, _, reset_at)| *reset_at > now);
        while requests.len() >= MAX_KEYS {
            requests.remove(0);
        }
    }
    match requests.iter_mut().find(|(k, _, _)| k == key) {
        Some(entry) if entry.2 > now => {
            if entry.1 >= MAX_REQUESTS_PER_WINDOW {
                return false;
            }
            entry.1 += 1;
            true
        }
        Some(entry) => {
            entry.1 = 1;
            entry.2 = now + RATE_WINDOW_MS;
            true
        }
        None => {
            requests.push((key.to_owned(), 1, now + RATE_WINDOW_MS));
            true
        }
    }
}

/// A ticket's SHA-256, in hex.
fn digest(value: &str) -> String {
    super::authcommon::hex(&<sha2::Sha256 as sha2::Digest>::digest(value.as_bytes()))
}

/// A ticket by its SHA-256 digest.
#[derive(Debug, Clone)]
struct Ticket {
    digest: String,
    user_id: i64,
    expires_at: i64,
}

static TICKETS: Mutex<Vec<Ticket>> = Mutex::new(Vec::new());

fn store(ticket: Ticket) {
    let mut tickets = crate::sync::lock(&TICKETS);
    let now = now_ms();
    tickets.retain(|t| t.expires_at > now);
    while tickets.len() >= MAX_TICKETS {
        tickets.remove(0);
    }
    tickets.push(ticket);
}

/// The user a live ticket was issued to.
fn peek(ticket: &str) -> Option<i64> {
    let digest = digest(ticket);
    let now = now_ms();
    crate::sync::lock(&TICKETS)
        .iter()
        .find(|t| t.digest == digest && t.expires_at > now)
        .map(|t| t.user_id)
}

/// Spends a live ticket. False when it was spent or expired meanwhile.
fn spend(ticket: &str) -> bool {
    let digest = digest(ticket);
    let now = now_ms();
    let mut tickets = crate::sync::lock(&TICKETS);
    let before = tickets.len();
    tickets.retain(|t| !(t.digest == digest && t.expires_at > now));
    tickets.len() != before
}

fn no_store(mut outcome: Outcome) -> Outcome {
    if let Outcome::Done(res) = &mut outcome {
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    outcome
}

/// `{ code }` with a status, never cached.
fn code(ctx: &Ready<'_>, status: u16, code: &str) -> Outcome {
    let mut body = Map::new();
    body.insert(String::from("code"), Value::from(code));
    no_store(ctx.json_with(status, &Value::Object(body)))
}

fn ticket_like(s: &str) -> bool {
    s.len() == 43
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The body's string field, or the validator's answer.
fn field<'r>(ctx: &'r Ready<'_>, key: &str) -> Result<&'r str, String> {
    match &ctx.body {
        Some(Value::Object(body)) => body
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{key} is the validator's")),
        _ => Err(String::from("a body that isn't an object")),
    }
}

/// A user's Jellyfin link: user ID, token and device ID, when all are set.
async fn link(ctx: &Ready<'_>, user_id: i64) -> anyhow::Result<Option<(String, String, String)>> {
    let row = ctx
        .state
        .db
        .rows(
            r#"SELECT "jellyfinUserId", "jellyfinAuthToken", "jellyfinDeviceId" FROM "user" WHERE "id" = ?1"#,
            &[Bind::Int(user_id)],
        )
        .await?
        .into_iter()
        .next();
    let Some(row) = row else { return Ok(None) };
    let text = |key: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Ok((|| {
        Some((
            text("jellyfinUserId")?,
            text("jellyfinAuthToken")?,
            text("jellyfinDeviceId")?,
        ))
    })())
}

/// `normalizeJellyfinUrl`: an http(s) URL without credentials or a
/// trailing slash.
fn normalize_url(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let url = reqwest::Url::parse(trimmed).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none_or(str::is_empty)
        || !matches!(url.scheme(), "http" | "https")
    {
        return None;
    }
    let text = url.as_str();
    Some(text.strip_suffix('/').unwrap_or(text).to_owned())
}

/// The Jellyfin URLs to offer a player: the external one first, since the
/// player usually runs off the server's network, then the internal one.
fn player_hosts(ctx: &Ready<'_>) -> Vec<String> {
    let external = match ctx.settings.get("/jellyfin/externalHostname") {
        Some(Value::String(s)) => normalize_url(s),
        _ => None,
    };
    let internal = normalize_url(&settings_hostname(ctx));
    let mut hosts: Vec<String> = external.into_iter().chain(internal).collect();
    hosts.dedup();
    hosts
}

/// What a ticket stands for, checked against Jellyfin.
struct Pairing {
    hosts: Vec<String>,
    server_id: Value,
    user_id: String,
    token: String,
}

/// Looks the ticket's user up and asks Jellyfin who the token belongs to.
async fn pairing(ctx: &Ready<'_>, ticket: &str) -> Result<Result<Pairing, Outcome>, String> {
    let Some(user) = peek(ticket) else {
        return Ok(Err(code(ctx, 401, "ticket_expired")));
    };
    if media_server_type(ctx)? != JELLYFIN {
        return Ok(Err(code(ctx, 409, "unsupported_media_server")));
    }
    let Some((user_id, token, device_id)) = link(ctx, user)
        .await
        .map_err(|e| format!("database: {e:#}"))?
    else {
        return Ok(Err(code(ctx, 409, "not_linked")));
    };
    let hosts = player_hosts(ctx);
    let version = client_version(ctx, current_type(ctx));
    let mut last = "server_unreachable";
    // Foreseerr reaches Jellyfin best on its internal address, so ask there
    // first; the player gets every address.
    for host in hosts.iter().rev() {
        let jf = Jellyfin::new(
            &ctx.state.outbound,
            host,
            authorization(Some(&token), Some(&device_id), &version),
            Some(Duration::from_secs(5)),
        );
        match jf.call(Method::GET, "/Users/Me", None, &[]).await {
            Ok(me) => {
                let id = prop(&me, "Id").ok().flatten().and_then(Value::as_str);
                let server_id = prop(&me, "ServerId").ok().flatten().cloned();
                if id != Some(user_id.as_str()) {
                    return Ok(Err(code(ctx, 401, "token_invalid")));
                }
                return Ok(Ok(Pairing {
                    hosts: hosts.clone(),
                    server_id: server_id.unwrap_or(Value::Null),
                    user_id,
                    token,
                }));
            }
            Err(CallError::Status(401 | 403)) => last = "token_invalid",
            Err(CallError::Status(_) | CallError::NoResponse(_)) => {}
        }
    }
    let status = if last == "token_invalid" { 401 } else { 503 };
    Ok(Err(code(ctx, status, last)))
}

/// The server and user a pairing is for.
fn describe(pairing: &Pairing) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert(
        String::from("serverUrls"),
        Value::from(pairing.hosts.clone()),
    );
    out.insert(String::from("serverId"), pairing.server_id.clone());
    out.insert(String::from("userId"), Value::from(pairing.user_id.clone()));
    out
}

fn issue<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move { finish(issue_route(ctx).await) })
}

/// `POST /player/pair-tickets`.
async fn issue_route(ctx: &Ready<'_>) -> Step {
    ctx.no_query()?;
    let user = ctx.authenticated(0)?;
    if !allow_request(&format!("player-issue:user:{}", user.id)) {
        return Ok(code(ctx, 429, "rate_limited"));
    }
    let linked = match media_server_type(ctx)? {
        JELLYFIN => link(ctx, user.id)
            .await
            .map_err(|e| format!("database: {e:#}"))?
            .is_some(),
        SILO => silo_link(ctx, user.id).await?.is_some(),
        _ => return Ok(code(ctx, 409, "unsupported_media_server")),
    };
    if !linked {
        return Ok(code(ctx, 409, "not_linked"));
    }
    let bytes = random_bytes(32)?;
    let ticket = BASE64_URL_SAFE_NO_PAD.encode(bytes);
    store(Ticket {
        digest: digest(&ticket),
        user_id: user.id,
        expires_at: now_ms() + TICKET_LIFETIME_MS,
    });
    let mut out = Map::new();
    out.insert(String::from("ticket"), Value::from(ticket));
    out.insert(String::from("expiresIn"), Value::from(TICKET_LIFETIME_MS));
    Ok(no_store(ctx.json_with(201, &Value::Object(out))))
}

/// The ticket from the body after the per-address rate check.
fn redeemable<'r>(
    ctx: &'r Ready<'_>,
    kind: &str,
) -> Result<Result<&'r str, Outcome>, super::Fallback> {
    ctx.no_query()?;
    let ticket = field(ctx, "ticket")?;
    if !ticket_like(ticket) {
        return Err(String::from("ticket is the validator's").into());
    }
    let ip = client_ip(ctx)?;
    if !allow_request(&format!("player-{kind}:ip:{ip}")) {
        return Ok(Err(code(ctx, 429, "rate_limited")));
    }
    Ok(Ok(ticket))
}

fn info<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move { finish(info_route(ctx).await) })
}

/// `POST /player/pair-tickets/info`: who and where, without spending it.
async fn info_route(ctx: &Ready<'_>) -> Step {
    let ticket = match redeemable(ctx, "info")? {
        Ok(ticket) => ticket,
        Err(outcome) => return Ok(outcome),
    };
    if peek(ticket).is_some() && media_server_type(ctx)? == SILO {
        return Ok(match silo_pairing(ctx, ticket).await? {
            Ok(pairing) => no_store(ctx.json(&Value::Object(pairing.describe()))),
            Err(outcome) => outcome,
        });
    }
    let pairing = match pairing(ctx, ticket).await? {
        Ok(pairing) => pairing,
        Err(outcome) => return Ok(outcome),
    };
    Ok(no_store(ctx.json(&Value::Object(describe(&pairing)))))
}

fn redeem<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move { finish(redeem_route(ctx).await) })
}

/// `POST /player/pair-tickets/redeem`: spends the ticket for the user's
/// linked Jellyfin session.
async fn redeem_route(ctx: &Ready<'_>) -> Step {
    let ticket = match redeemable(ctx, "redeem")? {
        Ok(ticket) => ticket,
        Err(outcome) => return Ok(outcome),
    };
    if peek(ticket).is_some() && media_server_type(ctx)? == SILO {
        return silo_redeem(ctx, ticket).await;
    }
    let pairing = match pairing(ctx, ticket).await? {
        Ok(pairing) => pairing,
        Err(outcome) => return Ok(outcome),
    };
    if !spend(ticket) {
        return Ok(code(ctx, 409, "ticket_used"));
    }
    let mut out = describe(&pairing);
    out.insert(String::from("accessToken"), Value::from(pairing.token));
    Ok(no_store(ctx.json(&Value::Object(out))))
}

/// A user's Silo link: account, profile and username, when the account
/// and profile are set.
async fn silo_link(ctx: &Ready<'_>, user_id: i64) -> Result<Option<SiloLink>, String> {
    let row = ctx
        .state
        .db
        .rows(
            r#"SELECT "siloUserId", "siloProfileId", "siloUsername" FROM "user" WHERE "id" = ?1"#,
            &[Bind::Int(user_id)],
        )
        .await
        .map_err(|e| format!("database: {e:#}"))?
        .into_iter()
        .next();
    let Some(row) = row else { return Ok(None) };
    let text = |key: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Ok((|| {
        Some(SiloLink {
            account_id: text("siloUserId")?,
            profile_id: text("siloProfileId")?,
            username: text("siloUsername").unwrap_or_default(),
        })
    })())
}

/// The Silo account and profile a Foreseerr user acts as.
struct SiloLink {
    account_id: String,
    profile_id: String,
    username: String,
}

/// What a ticket stands for on Silo, checked against Silo.
struct SiloPairing {
    user_id: i64,
    hosts: Vec<String>,
    server_id: String,
    link: SiloLink,
    profile: crate::silo::Profile,
}

impl SiloPairing {
    /// `PlayerPairing` for Silo.
    fn describe(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert(String::from("serverType"), Value::from("silo"));
        out.insert(String::from("serverUrls"), Value::from(self.hosts.clone()));
        out.insert(
            String::from("serverId"),
            Value::from(self.server_id.clone()),
        );
        out.insert(
            String::from("userId"),
            Value::from(self.link.account_id.clone()),
        );
        out.insert(
            String::from("username"),
            Value::from(self.link.username.clone()),
        );
        out.insert(
            String::from("profileId"),
            Value::from(self.profile.id.clone()),
        );
        out.insert(
            String::from("profileName"),
            Value::from(self.profile.name.clone()),
        );
        out.insert(
            String::from("profileHasPin"),
            Value::Bool(self.profile.has_pin),
        );
        out
    }
}

/// The Silo URLs to offer a player: the external one first, then the one
/// Foreseerr uses.
fn silo_hosts(ctx: &Ready<'_>) -> Vec<String> {
    let external = match ctx.settings.get("/silo/externalHostname") {
        Some(Value::String(s)) => normalize_url(s),
        _ => None,
    };
    let internal = normalize_url(&crate::silo::hostname(&ctx.settings));
    let mut hosts: Vec<String> = external.into_iter().chain(internal).collect();
    hosts.dedup();
    hosts
}

/// Looks the ticket's user up, and asks Silo (with Foreseerr's API key)
/// whether the account still has the linked profile.
async fn silo_pairing(
    ctx: &Ready<'_>,
    ticket: &str,
) -> Result<Result<SiloPairing, Outcome>, String> {
    let Some(user_id) = peek(ticket) else {
        return Ok(Err(code(ctx, 401, "ticket_expired")));
    };
    let Some(link) = silo_link(ctx, user_id).await? else {
        return Ok(Err(code(ctx, 409, "not_linked")));
    };
    let server = crate::silo::Silo::from_settings(ctx.state.outbound.clone(), &ctx.settings);
    let profiles = match server.admin_user_profiles(&link.account_id).await {
        Ok(profiles) => profiles,
        Err(e) if e.status() == Some(404) => return Ok(Err(code(ctx, 409, "not_linked"))),
        Err(e) => {
            tracing::warn!("Reading the Silo account for the player failed: {e}");
            return Ok(Err(code(ctx, 503, "server_unreachable")));
        }
    };
    let Some(profile) = profiles.into_iter().find(|p| p.id == link.profile_id) else {
        return Ok(Err(code(ctx, 409, "not_linked")));
    };
    let server_id = ctx
        .settings
        .get("/silo/serverId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok(Ok(SiloPairing {
        user_id,
        hosts: silo_hosts(ctx),
        server_id,
        link,
        profile,
    }))
}

/// A Silo user code as Silo looks it up: digits only, 6 to 8 of them.
fn user_code(value: &str) -> Option<String> {
    let digits: String = value.chars().filter(|c| !matches!(c, ' ' | '-')).collect();
    (digits.len() == 8 && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

/// An optional string field of the body.
fn optional_field<'r>(ctx: &'r Ready<'_>, key: &str) -> Option<&'r str> {
    match &ctx.body {
        Some(Value::Object(body)) => body.get(key).and_then(Value::as_str),
        _ => None,
    }
}

/// Whether a device request may be approved for the player.
fn approvable(
    request: &crate::silo::DeviceLogin,
    binding: Option<&str>,
) -> Result<(), (u16, &'static str)> {
    if request.status != "pending" {
        return Err((409, "device_request_not_pending"));
    }
    if request.client_purpose != "device_login" || request.temporary {
        return Err((409, "device_request_invalid"));
    }
    if request.binding.as_deref().filter(|b| !b.is_empty()) != binding {
        return Err((409, "device_binding_mismatch"));
    }
    Ok(())
}

/// `POST /player/pair-tickets/redeem` on Silo: approves the device sign-in
/// the player opened (`siloUserCode`, and `siloBinding` when it bound the
/// request), as the user's account, with the session Foreseerr keeps.
async fn silo_redeem(ctx: &Ready<'_>, ticket: &str) -> Step {
    let Some(code_digits) = optional_field(ctx, "siloUserCode").and_then(user_code) else {
        return Ok(code(ctx, 400, "invalid_user_code"));
    };
    let binding = optional_field(ctx, "siloBinding").filter(|b| !b.is_empty());
    let pairing = match silo_pairing(ctx, ticket).await? {
        Ok(pairing) => pairing,
        Err(outcome) => return Ok(outcome),
    };
    // The request, read with Foreseerr's key before anything is spent.
    let server = crate::silo::Silo::from_settings(ctx.state.outbound.clone(), &ctx.settings);
    match server.device_login(&code_digits).await {
        Ok(request) => {
            if let Err((status, why)) = approvable(&request, binding) {
                return Ok(code(ctx, status, why));
            }
        }
        Err(e) if e.status() == Some(404) => return Ok(code(ctx, 404, "device_request_not_found")),
        Err(e) => {
            tracing::warn!("Looking up the player's Silo sign-in failed: {e}");
            return Ok(code(ctx, 503, "server_unreachable"));
        }
    }
    let session = match session_for(ctx, &pairing).await {
        Ok(session) => session,
        Err(outcome) => return Ok(outcome),
    };
    if !spend(ticket) {
        return Ok(code(ctx, 409, "ticket_used"));
    }
    let mut approved = session.approve_device(&code_digits).await;
    if matches!(&approved, Err(e) if e.status() == Some(401)) {
        // The cached access token was revoked: renew once.
        crate::silosession::refused(pairing.user_id);
        if let Ok(session) = session_for(ctx, &pairing).await {
            approved = session.approve_device(&code_digits).await;
        }
    }
    match approved {
        Ok(status) if status == "approved" => {
            let mut out = pairing.describe();
            out.insert(String::from("status"), Value::from("approved"));
            Ok(no_store(ctx.json(&Value::Object(out))))
        }
        Ok(_) => Ok(code(ctx, 409, "device_request_not_pending")),
        Err(e) => {
            tracing::warn!("Approving the player's Silo sign-in failed: {e}");
            Ok(match e.status() {
                Some(401 | 403) => {
                    if let Err(e) = crate::silosession::forget(ctx.state, pairing.user_id).await {
                        tracing::warn!("Forgetting the Silo session failed: {e:?}");
                    }
                    code(ctx, 409, "silo_sign_in_required")
                }
                Some(404) => code(ctx, 404, "device_request_not_found"),
                Some(409 | 410) => code(ctx, 409, "device_request_not_pending"),
                Some(429) => code(ctx, 429, "rate_limited"),
                _ => code(ctx, 503, "server_unreachable"),
            })
        }
    }
}

/// The user's kept Silo session, when it is the linked account's.
async fn session_for(ctx: &Ready<'_>, pairing: &SiloPairing) -> Result<crate::silo::Silo, Outcome> {
    use crate::silosession::SessionError;
    match crate::silosession::client(ctx.state, &ctx.settings, pairing.user_id).await {
        Ok((session, account)) if account == pairing.link.account_id => Ok(session),
        Ok(_) => {
            // Kept for an account the user is no longer linked to.
            if let Err(e) = crate::silosession::forget(ctx.state, pairing.user_id).await {
                tracing::warn!("Forgetting the Silo session failed: {e:?}");
            }
            Err(code(ctx, 409, "silo_sign_in_required"))
        }
        Err(SessionError::SignInRequired) => Err(code(ctx, 409, "silo_sign_in_required")),
        Err(SessionError::Unavailable(why)) => {
            tracing::warn!("Renewing the Silo session failed: {why}");
            Err(code(ctx, 503, "server_unreachable"))
        }
        Err(SessionError::Internal(why)) => Err(ctx.error(500, &why)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_windows() {
        let mut requests = Vec::new();
        for _ in 0..10 {
            assert!(allow_in(&mut requests, "k", 1000), "within the window");
        }
        assert!(!allow_in(&mut requests, "k", 1000), "eleventh is refused");
        assert!(allow_in(&mut requests, "k", 61_000), "a new window");
        assert!(allow_in(&mut requests, "other", 1000), "keys apart");
    }

    #[test]
    fn digests() {
        assert_eq!(
            digest("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    fn ticket(id: &str, user_id: i64, expires_at: i64) -> Ticket {
        Ticket {
            digest: digest(id),
            user_id,
            expires_at,
        }
    }

    #[test]
    fn tickets_are_single_use() {
        let id = "a".repeat(43);
        store(ticket(&id, 7, now_ms() + 60_000));
        assert_eq!(peek(&id), Some(7), "peek leaves it");
        assert_eq!(peek(&id), Some(7), "still there");
        assert!(spend(&id), "first spend");
        assert!(!spend(&id), "second spend");
        assert_eq!(peek(&id), None, "gone");
    }

    #[test]
    fn expired_tickets_do_not_count() {
        let id = "b".repeat(43);
        store(ticket(&id, 3, now_ms() - 1));
        assert_eq!(peek(&id), None);
        assert!(!spend(&id));
    }

    fn request(status: &str, binding: Option<&str>) -> crate::silo::DeviceLogin {
        crate::silo::DeviceLogin {
            status: status.to_owned(),
            client_purpose: String::from("device_login"),
            temporary: false,
            device_name: String::from("Foreseerr Player"),
            binding: binding.map(str::to_owned),
        }
    }

    #[test]
    fn silo_device_request_as_looked_up() -> Result<(), serde_json::Error> {
        let looked_up: crate::silo::DeviceLogin =
            serde_json::from_str(&crate::silo::tests::fixture("device_login_pending"))?;
        let binding = looked_up.binding.clone();
        assert_eq!(approvable(&looked_up, binding.as_deref()), Ok(()));
        assert_eq!(
            approvable(
                &looked_up,
                Some("mANMzoGDKX-lOkBlbMMeokfsNucsWKqwJ_5XgqR_E4h")
            ),
            Err((409, "device_binding_mismatch")),
            "another player's binding"
        );
        Ok(())
    }

    #[test]
    fn silo_device_requests() {
        assert_eq!(user_code("1957-7571").as_deref(), Some("19577571"));
        assert_eq!(user_code("1957 7571").as_deref(), Some("19577571"));
        assert_eq!(user_code("123456"), None, "a Jellyfin Quick Connect code");
        assert_eq!(user_code("1957-757a"), None);
        assert_eq!(approvable(&request("pending", None), None), Ok(()));
        assert_eq!(
            approvable(&request("pending", Some("b")), Some("b")),
            Ok(()),
            "bound to the player's secret"
        );
        assert_eq!(
            approvable(&request("pending", Some("b")), None),
            Err((409, "device_binding_mismatch")),
            "a bound request needs its binding"
        );
        assert_eq!(
            approvable(&request("pending", None), Some("b")),
            Err((409, "device_binding_mismatch"))
        );
        assert_eq!(
            approvable(&request("approved", None), None),
            Err((409, "device_request_not_pending"))
        );
        let mut temporary = request("pending", None);
        temporary.temporary = true;
        assert_eq!(
            approvable(&temporary, None),
            Err((409, "device_request_invalid")),
            "a remote-playback handoff isn't a sign-in"
        );
    }

    #[test]
    fn shapes() {
        assert!(ticket_like(&("a_-".repeat(14) + "b")));
        assert!(!ticket_like("short"));
        assert_eq!(
            normalize_url("https://jf.example.com/").as_deref(),
            Some("https://jf.example.com")
        );
        assert_eq!(normalize_url("http://u:p@x"), None);
    }
}
