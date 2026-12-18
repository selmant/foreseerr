//! A client for Silo's native API (`/api/v2`).
//!
//! Silo also serves a Jellyfin-compatible API, but that one never reports
//! an account as an administrator and lists only the caller's own user, so
//! Foreseerr talks to the native one: bearer credentials (an API key, or a
//! login session's access token), JSON bodies, string ids, cursor paging
//! and RFC 9457 problem answers. The contract is Silo's
//! `contracts/api/v2/openapi.json`.
//!
//! Foreseerr keeps one long-lived credential for server-wide reads: an
//! unscoped API key of an administrator account, minted at setup through
//! the administrator's sign-in (`POST /admin/api-keys`). It also reads a
//! user's library as their profile (`/admin/users/{id}/profiles/{pid}/…`).
//! Per-user sign-ins open a login session that Foreseerr keeps (sealed, see
//! `crate::silosession`) for what only the account itself may do: approve
//! the Foreseerr Player's device sign-in and mark titles watched.

use std::fmt;
use std::time::Duration;

use reqwest::header::{HeaderMap, ACCEPT, AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;

use crate::media::js_string;
use crate::settings::public::truthy;
use crate::settings::Settings;

/// The native API's path prefix.
const API: &str = "/api/v2";
/// `X-Silo-Device-Id`: letters, digits, `.`, `_`, `:` or `-`. One id for
/// every Foreseerr sign-in, so Silo lists them as one device.
pub const DEVICE_ID: &str = "foreseerr";
/// `X-Silo-Device-Name`.
const DEVICE_NAME: &str = "Foreseerr";
/// `X-Silo-Device-Platform`.
const DEVICE_PLATFORM: &str = "server";
/// How long one request may take.
pub const TIMEOUT: Duration = Duration::from_secs(20);
/// The largest page Silo serves.
pub const PAGE_LIMIT: u32 = 200;
/// How many times a read is retried when Silo asks the client to wait
/// (`429`, or `503` with `Retry-After`).
const RETRIES: usize = 3;
/// The longest wait a read honours before giving up; a longer
/// `Retry-After` is reported to the caller instead.
const MAX_WAIT: Duration = Duration::from_secs(30);
/// A bound on cursor pages, against a server that never stops paging.
const MAX_PAGES: usize = 100_000;

/// `MediaServerType.SILO`.
pub const SERVER_TYPE: i64 = 5;
/// `UserType.SILO`.
pub const USER_TYPE: i64 = 5;

/// What the answer of a failed Silo call said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The HTTP status.
    pub status: u16,
    /// The problem identifier: the last segment of `type`
    /// (`invalid_token`, `rate_limited`, …), empty without a problem body.
    pub code: String,
    /// `detail`, else `title`; human text, never used for control flow.
    pub detail: String,
    /// `Retry-After`, when Silo sent one.
    pub retry_after: Option<Duration>,
}

/// Why a Silo call gave no usable answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiloError {
    /// No answer: the address, DNS, TLS or a timeout.
    Unreachable(String),
    /// An error status, with its problem body when there was one.
    Problem(Problem),
    /// A success status whose body isn't what the contract describes.
    Unexpected(String),
}

impl SiloError {
    /// The HTTP status of an error answer.
    #[must_use]
    pub const fn status(&self) -> Option<u16> {
        match self {
            Self::Problem(p) => Some(p.status),
            Self::Unreachable(_) | Self::Unexpected(_) => None,
        }
    }

    /// The problem identifier of an error answer.
    #[must_use]
    pub const fn code(&self) -> Option<&str> {
        match self {
            Self::Problem(p) if !p.code.is_empty() => Some(p.code.as_str()),
            Self::Problem(_) | Self::Unreachable(_) | Self::Unexpected(_) => None,
        }
    }
}

impl fmt::Display for SiloError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable(why) => write!(f, "Silo is unreachable: {why}"),
            Self::Problem(p) => {
                write!(f, "Silo answered {}", p.status)?;
                if !p.code.is_empty() {
                    write!(f, " {}", p.code)?;
                }
                if !p.detail.is_empty() {
                    write!(f, ": {}", p.detail)?;
                }
                Ok(())
            }
            Self::Unexpected(why) => write!(f, "Silo answered in an unexpected shape: {why}"),
        }
    }
}

impl std::error::Error for SiloError {}

/// `{ items, page }`, the shape of every Silo collection.
#[derive(Debug, Deserialize)]
struct Page<T> {
    items: Vec<T>,
    #[serde(default)]
    page: Option<PageInfo>,
}

#[derive(Debug, Default, Deserialize)]
struct PageInfo {
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    next_cursor: Option<String>,
}

/// `getServerIdentity`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerIdentity {
    /// Stable across addresses, restarts and renames.
    pub server_id: String,
}

/// `Account`: a login account as sign-in reports it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Account {
    /// The account id.
    pub id: String,
    /// The login name.
    pub username: String,
    /// Contact email, empty when none is set.
    #[serde(default)]
    pub email: String,
    /// `admin` or `user`.
    pub role: String,
    /// The account holds a temporary password and may do nothing else
    /// until it is replaced.
    #[serde(default)]
    pub password_change_required: bool,
}

impl Account {
    /// Whether the account is a server administrator.
    #[must_use]
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }
}

/// `TokenPair`: what a sign-in opens.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TokenPair {
    /// The bearer access token.
    pub access_token: String,
    /// The refresh token for `refreshSession`.
    pub refresh_token: String,
    /// The access token's lifetime in seconds.
    pub expires_in: i64,
    /// The account signed in.
    pub user: Account,
}

/// `RefreshedTokens`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RefreshedTokens {
    /// The new bearer access token.
    pub access_token: String,
    /// The refresh token for the next refresh.
    pub refresh_token: String,
    /// The access token's lifetime in seconds.
    pub expires_in: i64,
}

/// A household profile (`Profile` and `AdminAccountProfile` share these).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Profile {
    /// The profile id (a UUID).
    pub id: String,
    /// The profile name.
    pub name: String,
    /// The household's main profile (not the server admin role).
    #[serde(default)]
    pub is_primary: bool,
    /// Locked with a PIN.
    #[serde(default)]
    pub has_pin: bool,
}

/// The profile Foreseerr acts as for an account: its primary one, else the
/// first listed.
#[must_use]
pub fn primary_profile(profiles: &[Profile]) -> Option<&Profile> {
    profiles
        .iter()
        .find(|p| p.is_primary)
        .or_else(|| profiles.first())
}

/// `AdminUser`, the parts Foreseerr reads.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AdminUser {
    /// The account id.
    pub id: String,
    /// The login name.
    pub username: String,
    /// Contact email, empty when none is set.
    #[serde(default)]
    pub email: String,
    /// `admin` or `user`.
    pub role: String,
    /// Disabled accounts can't sign in.
    #[serde(default = "yes")]
    pub enabled: bool,
}

const fn yes() -> bool {
    true
}

/// `AdminAPIKeyCreated`, the parts Foreseerr keeps.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CreatedKey {
    /// The key's id, for revoking it.
    pub id: String,
    /// The credential, disclosed only in this answer.
    pub key: String,
}

/// `Library`, the parts Foreseerr reads.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Library {
    /// The library id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// `movies`, `series`, `mixed`, `audiobooks`, `ebooks`, `podcasts`,
    /// `manga`; free-form while Silo is pre-1.0.
    #[serde(rename = "type")]
    pub kind: String,
    /// Disabled libraries are left out of the catalog.
    #[serde(default = "yes")]
    pub enabled: bool,
}

impl Library {
    /// Whether the library can hold movies or series: the kinds the
    /// catalog listing reads.
    #[must_use]
    pub fn is_video(&self) -> bool {
        matches!(self.kind.as_str(), "movies" | "series" | "mixed")
    }

    /// The Foreseerr library type: `movie` for a movie library, `show`
    /// for everything else, as the Jellyfin mapping does.
    #[must_use]
    pub fn foreseerr_type(&self) -> &'static str {
        if self.kind == "movies" {
            "movie"
        } else {
            "show"
        }
    }
}

/// `AdminCatalogItemVersion`, the parts Foreseerr reads.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Version {
    /// The library holding the file.
    pub library_id: String,
    /// `480p`, `720p`, `1080p`, `2160p`, `4320p`; absent when the file
    /// wasn't probed.
    #[serde(default)]
    pub resolution: Option<String>,
}

impl Version {
    /// Whether the file is 4K.
    #[must_use]
    pub fn is4k(&self) -> bool {
        self.resolution.as_deref().is_some_and(is4k_resolution)
    }
}

/// Whether a Silo resolution label is 4K or more.
///
/// Silo buckets a file by its frame (`scanner.ResolutionLabel`): up to
/// 2560×1440 is `1080p`, anything larger `2160p` or `4320p`. Older rows
/// may say `4k`. The Jellyfin scan counts a width over 2000 pixels as
/// 4K, so a 2560×1440 file is 4K there and standard here.
#[must_use]
pub fn is4k_resolution(label: &str) -> bool {
    let label = label.trim().to_ascii_lowercase();
    matches!(label.as_str(), "2160p" | "4320p" | "4k" | "uhd" | "8k")
}

/// `AdminCatalogItem`, the parts Foreseerr reads.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CatalogItem {
    /// The item id (`movie-tmdb-603`, `episode-tvdb-81189-1-1`, …).
    pub content_id: String,
    /// `movie`, `series` or `episode`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The title; an episode's own title.
    #[serde(default)]
    pub title: String,
    /// Release year; an episode's air-date year.
    #[serde(default)]
    pub year: Option<i64>,
    /// TMDB id: the movie's, the series', or for an episode the episode's.
    #[serde(default)]
    pub tmdb_id: Option<String>,
    /// TVDB id, the same way.
    #[serde(default)]
    pub tvdb_id: Option<String>,
    /// `IMDb` id.
    #[serde(default)]
    pub imdb_id: Option<String>,
    /// Every enabled library the item is in.
    #[serde(default)]
    pub library_ids: Vec<String>,
    /// When Silo first saw the item (RFC 3339).
    #[serde(default)]
    pub added_at: Option<String>,
    /// An episode's series.
    #[serde(default)]
    pub series_id: Option<String>,
    /// An episode's season.
    #[serde(default)]
    pub season_number: Option<i64>,
    /// An episode's number in its season.
    #[serde(default)]
    pub episode_number: Option<i64>,
    /// Each present file; empty for a series, and for an episode whose
    /// file is listed under an earlier episode it shares a file with.
    #[serde(default)]
    pub versions: Vec<Version>,
}

impl CatalogItem {
    /// A numeric provider id (`tmdb_id`, `tvdb_id`).
    fn number(id: Option<&String>) -> Option<i64> {
        id.and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|n| *n > 0)
    }

    /// The TMDB id as a number.
    #[must_use]
    pub fn tmdb(&self) -> Option<i64> {
        Self::number(self.tmdb_id.as_ref())
    }

    /// The TVDB id as a number.
    #[must_use]
    pub fn tvdb(&self) -> Option<i64> {
        Self::number(self.tvdb_id.as_ref())
    }

    /// The `IMDb` id, when there is one.
    #[must_use]
    pub fn imdb(&self) -> Option<&str> {
        self.imdb_id.as_deref().filter(|s| !s.is_empty())
    }

    /// Whether some file is 4K.
    #[must_use]
    pub fn has4k(&self) -> bool {
        self.versions.iter().any(Version::is4k)
    }

    /// Whether some file is below 4K.
    #[must_use]
    pub fn has_standard(&self) -> bool {
        self.versions.iter().any(|v| !v.is4k())
    }
}

/// The filters of `listAdminCatalogItems`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogFilter {
    /// Only items in this library.
    pub library_id: Option<String>,
    /// `movie`, `series` or `episode`.
    pub kind: Option<&'static str>,
    /// Only items Silo first saw at or after this RFC 3339 instant.
    pub added_after: Option<String>,
    /// Only these items (at most 200).
    pub content_ids: Vec<String>,
}

impl CatalogFilter {
    fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        if let Some(library) = &self.library_id {
            query.push(("library_id", library.clone()));
        }
        if let Some(kind) = self.kind {
            query.push(("type", kind.to_owned()));
        }
        if let Some(after) = &self.added_after {
            query.push(("added_after", after.clone()));
        }
        for id in &self.content_ids {
            query.push(("content_ids", id.clone()));
        }
        query
    }
}

/// Whether Silo is the media server.
#[must_use]
pub fn is_media_server(settings: &Settings) -> bool {
    settings
        .get("/main/mediaServerType")
        .and_then(Value::as_i64)
        == Some(SERVER_TYPE)
}

/// `settings.silo`'s address: `${useSsl ? 'https' : 'http'}://${ip}:${port}${urlBase}`.
#[must_use]
pub fn hostname(settings: &Settings) -> String {
    hostname_of(settings.get("/silo").unwrap_or(&Value::Null))
}

/// The address of a `silo` settings object.
#[must_use]
pub fn hostname_of(silo: &Value) -> String {
    let scheme = if truthy(silo.get("useSsl")) {
        "https"
    } else {
        "http"
    };
    let url_base = silo
        .get("urlBase")
        .and_then(Value::as_str)
        .unwrap_or_default();
    format!(
        "{scheme}://{}:{}{}",
        js_string(silo.get("ip")),
        js_string(silo.get("port")),
        url_base.trim_end_matches('/')
    )
}

/// Where people open Silo: `externalHostname` when set, else the address
/// Foreseerr uses.
#[must_use]
pub fn web_host(settings: &Settings) -> String {
    let external = settings
        .get("/silo/externalHostname")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if external.is_empty() {
        hostname(settings)
    } else {
        external.trim_end_matches('/').to_owned()
    }
}

/// The Silo web page of an item.
#[must_use]
pub fn item_url(host: &str, content_id: &str) -> String {
    format!("{host}/item/{}", encode(content_id))
}

/// Percent-encoding for a path segment or a query value.
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            for nibble in [byte >> 4, byte & 0x0F] {
                out.push(
                    char::from_digit(u32::from(nibble), 16).map_or('0', |c| c.to_ascii_uppercase()),
                );
            }
        }
    }
    out
}

/// `Retry-After` as delta-seconds (what Silo sends); an HTTP date is
/// treated as no hint.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
}

/// The problem an error answer carries.
fn problem(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> Problem {
    let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let text = |key: &str| {
        parsed
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let code = text("type")
        .and_then(|t| t.trim_end_matches('/').rsplit('/').next())
        .unwrap_or_default()
        .to_owned();
    let detail = text("detail")
        .or_else(|| text("title"))
        .unwrap_or_default()
        .to_owned();
    Problem {
        status: status.as_u16(),
        code,
        detail,
        retry_after: retry_after(headers),
    }
}

/// Whether a read should wait and try again, and how long.
fn wait_for(problem: &Problem) -> Option<Duration> {
    let asks = problem.status == 429 || (problem.status == 503 && problem.retry_after.is_some());
    if !asks {
        return None;
    }
    let wait = problem.retry_after.unwrap_or(Duration::from_secs(1));
    (wait <= MAX_WAIT).then_some(wait)
}

/// One title of a catalog page as a profile sees it (`CatalogBrowseItem`),
/// the parts Foreseerr reads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct BrowseItem {
    /// The item id.
    pub content_id: String,
    /// What Play starts: the item itself, or a series' next episode for the
    /// profile (resume, else the next unwatched, else the first).
    #[serde(default)]
    pub play_content_id: Option<String>,
    /// `movie`, `series` or `episode`.
    #[serde(rename = "type", default)]
    pub kind: String,
    /// The title; an episode's own title.
    #[serde(default)]
    pub title: String,
    /// Release year.
    #[serde(default)]
    pub year: Option<i64>,
    /// Genres.
    #[serde(default)]
    pub genres: Vec<String>,
    /// Overview.
    #[serde(default)]
    pub overview: Option<String>,
    /// Runtime in minutes.
    #[serde(default)]
    pub runtime: Option<i64>,
    /// When Silo first saw the item (RFC 3339).
    #[serde(default)]
    pub added_at: Option<String>,
    /// The poster (an episode's still), a signed server-relative URL.
    #[serde(default)]
    pub poster_url: Option<String>,
    /// The backdrop, a signed server-relative URL.
    #[serde(default)]
    pub backdrop_url: Option<String>,
    /// TMDB id: the movie's, the series', or for an episode the episode's.
    #[serde(default)]
    pub tmdb_id: Option<String>,
    /// An episode's series.
    #[serde(default)]
    pub series_id: Option<String>,
    /// An episode's series title.
    #[serde(default)]
    pub series_title: Option<String>,
    /// An episode's season.
    #[serde(default)]
    pub season_number: Option<i64>,
    /// An episode's number in its season.
    #[serde(default)]
    pub episode_number: Option<i64>,
    /// The profile's state of the title.
    #[serde(default)]
    pub user_state: UserState,
}

impl BrowseItem {
    /// The TMDB id as a number (not an episode's: that one is the
    /// episode's own).
    #[must_use]
    pub fn tmdb(&self) -> Option<i64> {
        if self.kind == "episode" {
            return None;
        }
        CatalogItem::number(self.tmdb_id.as_ref())
    }
}

/// `CatalogUserState`, the parts Foreseerr reads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct UserState {
    /// Watched (a series: every episode).
    #[serde(default)]
    pub played: bool,
    /// A series' watched episodes.
    #[serde(default)]
    pub watched_count: Option<i64>,
    /// A series' episodes left to watch.
    #[serde(default)]
    pub unplayed_count: Option<i64>,
}

/// The profile's progress on one item (`CatalogItemUserData`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct UserData {
    /// Where playback stopped, in seconds.
    #[serde(default)]
    pub position_seconds: Option<f64>,
    /// The played file's length, in seconds.
    #[serde(default)]
    pub duration_seconds: Option<f64>,
    /// Started and not finished.
    #[serde(default)]
    pub is_in_progress: bool,
    /// Watched.
    #[serde(default)]
    pub played: bool,
}

impl UserData {
    /// How far playback got, in whole percent, while in progress.
    #[must_use]
    pub fn progress_percent(&self) -> Option<f64> {
        let (Some(position), Some(duration)) = (self.position_seconds, self.duration_seconds)
        else {
            return None;
        };
        (self.is_in_progress && duration > 0.0 && position > 0.0)
            .then(|| (position / duration * 100.0).round().clamp(0.0, 100.0))
    }
}

/// One item as a profile sees it (`CatalogItemDetail`), the parts Foreseerr
/// reads.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ItemDetail {
    /// What the browse listing carries too.
    #[serde(flatten)]
    pub item: BrowseItem,
    /// The profile's progress.
    #[serde(default)]
    pub user_data: Option<UserData>,
}

/// A page of a profile's catalog (`CatalogBrowseCollection`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct BrowsePage {
    /// The titles.
    pub items: Vec<BrowseItem>,
    /// How many titles match.
    #[serde(default)]
    pub total: Option<i64>,
    /// Paging.
    #[serde(default)]
    page: Option<BrowsePageInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
struct BrowsePageInfo {
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    next_cursor: Option<String>,
}

/// `CatalogFilters`, the parts Foreseerr reads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Filters {
    /// The genres the profile's titles have.
    #[serde(default)]
    pub genres: Vec<String>,
}

/// A device sign-in request as an approver looks it up (`DeviceLogin`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DeviceLogin {
    /// `pending`, `approved`, `denied`, `consumed`, `canceled`, `expired`.
    pub status: String,
    /// `device_login`, `remote_playback` or `jellyfin_quick_connect`.
    #[serde(default)]
    pub client_purpose: String,
    /// Whether the session it opens is temporary.
    #[serde(default)]
    pub temporary: bool,
    /// The device's name.
    #[serde(default)]
    pub device_name: String,
    /// The fingerprint the device started the request with, if any.
    #[serde(default)]
    pub binding: Option<String>,
}

/// A Silo server and the credential to use on it.
#[derive(Debug, Clone)]
pub struct Silo {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
    /// `X-Profile-Id`: the household profile requests act for.
    profile: Option<String>,
}

impl Silo {
    /// A client for `base` (scheme, host, port and URL base), with a
    /// bearer credential or none.
    #[must_use]
    pub fn new(http: reqwest::Client, base: &str, token: Option<&str>) -> Self {
        Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            token: token.filter(|t| !t.is_empty()).map(str::to_owned),
            profile: None,
        }
    }

    /// The configured server with Foreseerr's API key.
    #[must_use]
    pub fn from_settings(http: reqwest::Client, settings: &Settings) -> Self {
        Self::new(
            http,
            &hostname(settings),
            settings.get("/silo/apiKey").and_then(Value::as_str),
        )
    }

    /// The same server with another credential.
    #[must_use]
    pub fn with_token(&self, token: &str) -> Self {
        Self::new(self.http.clone(), &self.base, Some(token))
    }

    /// The same server and credential, acting for a household profile
    /// (`X-Profile-Id`).
    #[must_use]
    pub fn with_profile(&self, profile: &str) -> Self {
        let mut out = self.clone();
        out.profile = Some(profile.to_owned()).filter(|p| !p.is_empty());
        out
    }

    /// The address requests go to.
    #[must_use]
    pub fn base(&self) -> &str {
        &self.base
    }

    fn url(&self, path: &str, query: &[(&str, String)]) -> String {
        let mut url = format!("{}{API}{path}", self.base);
        for (i, (key, value)) in query.iter().enumerate() {
            url.push(if i == 0 { '?' } else { '&' });
            url.push_str(key);
            url.push('=');
            url.push_str(&encode(value));
        }
        url
    }

    /// One request. Reads (`GET`) wait and retry when Silo asks them to;
    /// everything else is sent once, since sign-ins and key creation must
    /// not be replayed after an uncertain answer.
    async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Vec<u8>, SiloError> {
        let url = self.url(path, query);
        let retry = method == Method::GET;
        let mut attempt = 0;
        loop {
            let mut req = self
                .http
                .request(method.clone(), &url)
                .timeout(TIMEOUT)
                .header(ACCEPT, "application/json, application/problem+json")
                .header("X-Silo-Device-Id", DEVICE_ID)
                .header("X-Silo-Device-Name", DEVICE_NAME)
                .header("X-Silo-Device-Platform", DEVICE_PLATFORM);
            if let Some(token) = &self.token {
                req = req.header(AUTHORIZATION, format!("Bearer {token}"));
            }
            if let Some(profile) = &self.profile {
                req = req.header("X-Profile-Id", profile);
            }
            if let Some(body) = body {
                req = req
                    .header(CONTENT_TYPE, "application/json")
                    .body(serde_json::to_vec(body).unwrap_or_default());
            }
            let res = req
                .send()
                .await
                .map_err(|e| SiloError::Unreachable(crate::outbound::describe(&e)))?;
            let status = res.status();
            let headers = res.headers().clone();
            let bytes = res
                .bytes()
                .await
                .map_err(|e| SiloError::Unreachable(crate::outbound::describe(&e)))?;
            if status.is_success() {
                return Ok(bytes.to_vec());
            }
            let problem = problem(status, &headers, &bytes);
            match wait_for(&problem) {
                Some(wait) if retry && attempt < RETRIES => {
                    attempt += 1;
                    tracing::debug!(
                        label = "Silo",
                        "Silo asked to wait {}s before {path}; retrying",
                        wait.as_secs()
                    );
                    tokio::time::sleep(wait).await;
                }
                Some(_) | None => return Err(SiloError::Problem(problem)),
            }
        }
    }

    async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<T, SiloError> {
        let bytes = self.send(method, path, query, body).await?;
        serde_json::from_slice(&bytes).map_err(|e| SiloError::Unexpected(format!("{path}: {e}")))
    }

    /// Every item of a cursor-paged collection.
    async fn all<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Vec<T>, SiloError> {
        let mut out = Vec::new();
        self.pages(path, query, |items: Vec<T>| {
            out.extend(items);
            Ok(())
        })
        .await?;
        Ok(out)
    }

    /// Hand each page of a cursor-paged collection to `each` as it comes.
    async fn pages<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        mut each: impl FnMut(Vec<T>) -> Result<(), SiloError>,
    ) -> Result<(), SiloError> {
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut params: Vec<(&str, String)> = query.to_vec();
            params.push(("limit", PAGE_LIMIT.to_string()));
            if let Some(cursor) = &cursor {
                params.push(("cursor", cursor.clone()));
            }
            let page: Page<T> = self.json(Method::GET, path, &params, None).await?;
            each(page.items)?;
            let info = page.page.unwrap_or_default();
            match info.next_cursor.filter(|c| !c.is_empty()) {
                Some(next) if info.has_more => cursor = Some(next),
                Some(_) | None => return Ok(()),
            }
        }
        Err(SiloError::Unexpected(format!("{path}: too many pages")))
    }

    /// `getServerIdentity` (public).
    ///
    /// # Errors
    ///
    /// When Silo can't be reached or answers otherwise.
    pub async fn identity(&self) -> Result<ServerIdentity, SiloError> {
        self.json(Method::GET, "/system/identity", &[], None).await
    }

    /// The server name the sign-in page shows (`getBranding`, public).
    ///
    /// # Errors
    ///
    /// When Silo can't be reached or answers otherwise.
    pub async fn server_name(&self) -> Result<String, SiloError> {
        let branding: Value = self.json(Method::GET, "/theme/branding", &[], None).await?;
        Ok(branding
            .get("server_name")
            .and_then(Value::as_str)
            .unwrap_or("Silo")
            .to_owned())
    }

    /// `login`: open a login session with a username and password.
    ///
    /// # Errors
    ///
    /// `401 invalid_token` for a wrong name or password, `429` when the
    /// name or address ran out of attempts.
    pub async fn login(&self, username: &str, password: &str) -> Result<TokenPair, SiloError> {
        let body = serde_json::json!({ "username": username, "password": password });
        self.json(Method::POST, "/auth/login", &[], Some(&body))
            .await
    }

    /// `refreshSession`.
    ///
    /// # Errors
    ///
    /// `401 session_expired` once the session is gone.
    pub async fn refresh(&self, refresh_token: &str) -> Result<RefreshedTokens, SiloError> {
        let body = serde_json::json!({ "refresh_token": refresh_token });
        self.json(Method::POST, "/auth/refresh", &[], Some(&body))
            .await
    }

    /// `logout`: revoke the caller's login session.
    ///
    /// # Errors
    ///
    /// When Silo refuses; an API key has no session to end.
    pub async fn logout(&self) -> Result<(), SiloError> {
        self.send(Method::POST, "/auth/logout", &[], None)
            .await
            .map(drop)
    }

    /// `listProfiles` for the caller's own account.
    ///
    /// # Errors
    ///
    /// When Silo refuses or can't be reached.
    pub async fn own_profiles(&self) -> Result<Vec<Profile>, SiloError> {
        let page: Page<Profile> = self.json(Method::GET, "/profiles", &[], None).await?;
        Ok(page.items)
    }

    /// `createAdminAPIKey`: an unscoped key for the caller's account.
    ///
    /// # Errors
    ///
    /// `403` unless the caller is an administrator's login session.
    pub async fn create_api_key(&self, label: &str) -> Result<CreatedKey, SiloError> {
        let body = serde_json::json!({ "label": label });
        self.json(Method::POST, "/admin/api-keys", &[], Some(&body))
            .await
    }

    /// `listAdminUsers`, every page.
    ///
    /// # Errors
    ///
    /// `403` unless the credential is an administrator's.
    pub async fn admin_users(&self) -> Result<Vec<AdminUser>, SiloError> {
        self.all("/admin/users", &[]).await
    }

    /// `listAdminUserProfiles` (one unpaged list).
    ///
    /// # Errors
    ///
    /// `403` unless the credential is an administrator's, `404` for an
    /// unknown account.
    pub async fn admin_user_profiles(&self, user_id: &str) -> Result<Vec<Profile>, SiloError> {
        let path = format!("/admin/users/{}/profiles", encode(user_id));
        let page: Page<Profile> = self.json(Method::GET, &path, &[], None).await?;
        Ok(page.items)
    }

    /// `listLibraries` (one unpaged list; Silo refuses `limit` here).
    ///
    /// # Errors
    ///
    /// When Silo refuses or can't be reached.
    pub async fn libraries(&self) -> Result<Vec<Library>, SiloError> {
        let page: Page<Library> = self.json(Method::GET, "/libraries", &[], None).await?;
        Ok(page.items)
    }

    /// `getAdminCatalogCapabilities`: what the catalog listing offers this
    /// credential (`item_listing`, `allowed`, …).
    ///
    /// # Errors
    ///
    /// `403` unless the credential is an administrator's.
    pub async fn admin_catalog_capabilities(&self) -> Result<Value, SiloError> {
        self.json(Method::GET, "/admin/catalog/capabilities", &[], None)
            .await
    }

    /// `listAdminCatalogItems`: hand each page to `each`.
    ///
    /// # Errors
    ///
    /// When Silo refuses or can't be reached, or `each` fails.
    pub async fn catalog_pages(
        &self,
        filter: &CatalogFilter,
        each: impl FnMut(Vec<CatalogItem>) -> Result<(), SiloError>,
    ) -> Result<(), SiloError> {
        self.pages("/admin/catalog/items", &filter.query(), each)
            .await
    }

    /// `listAdminCatalogItems`, every page.
    ///
    /// # Errors
    ///
    /// When Silo refuses or can't be reached.
    pub async fn catalog(&self, filter: &CatalogFilter) -> Result<Vec<CatalogItem>, SiloError> {
        self.all("/admin/catalog/items", &filter.query()).await
    }

    /// The path of a profile's catalog as an administrator reads it.
    fn profile_path(user_id: &str, profile_id: &str, rest: &str) -> String {
        format!(
            "/admin/users/{}/profiles/{}/catalog{rest}",
            encode(user_id),
            encode(profile_id)
        )
    }

    /// `queryAdminUserProfileCatalogItems`: one page of a profile's catalog,
    /// with its own access and watch state. `query` is a `CatalogQuery`.
    ///
    /// # Errors
    ///
    /// `403` unless the credential is an administrator's, `404` for an
    /// unknown account or profile, `422` for a query Silo can't run.
    pub async fn profile_query(
        &self,
        user_id: &str,
        profile_id: &str,
        query: &Value,
    ) -> Result<BrowsePage, SiloError> {
        let path = Self::profile_path(user_id, profile_id, "/query");
        let mut page: BrowsePage = self
            .json(
                Method::POST,
                &path,
                &[("poster_width", String::from("400"))],
                Some(query),
            )
            .await?;
        page.items.retain(|i| !i.content_id.is_empty());
        Ok(page)
    }

    /// Every page of a profile's catalog query, up to `max` titles.
    ///
    /// # Errors
    ///
    /// As [`Silo::profile_query`].
    pub async fn profile_query_all(
        &self,
        user_id: &str,
        profile_id: &str,
        query: &Value,
        max: usize,
    ) -> Result<Vec<BrowseItem>, SiloError> {
        let mut out: Vec<BrowseItem> = Vec::new();
        let mut body = query.clone();
        for _ in 0..MAX_PAGES {
            let page = self.profile_query(user_id, profile_id, &body).await?;
            out.extend(page.items);
            let info = page.page.unwrap_or_default();
            let next = info.next_cursor.filter(|c| !c.is_empty() && info.has_more);
            match (next, body.as_object_mut()) {
                (Some(cursor), Some(fields)) if out.len() < max => {
                    fields.insert(String::from("cursor"), Value::from(cursor));
                }
                _ => {
                    out.truncate(max);
                    return Ok(out);
                }
            }
        }
        Err(SiloError::Unexpected(String::from(
            "catalog query: too many pages",
        )))
    }

    /// `getAdminUserProfileCatalogItem`: one item as a profile sees it.
    ///
    /// # Errors
    ///
    /// `404` when the item doesn't exist or the profile may not see it.
    pub async fn profile_item(
        &self,
        user_id: &str,
        profile_id: &str,
        item_id: &str,
    ) -> Result<ItemDetail, SiloError> {
        let path = Self::profile_path(user_id, profile_id, &format!("/items/{}", encode(item_id)));
        self.json(
            Method::GET,
            &path,
            &[("poster_width", String::from("400"))],
            None,
        )
        .await
    }

    /// `getAdminUserProfileCatalogFilters`: the facets of a profile's
    /// catalog, for `type`.
    ///
    /// # Errors
    ///
    /// As [`Silo::profile_query`].
    pub async fn profile_filters(
        &self,
        user_id: &str,
        profile_id: &str,
        kind: &str,
    ) -> Result<Filters, SiloError> {
        let path = Self::profile_path(user_id, profile_id, "/filters");
        let query = [
            ("type", kind.to_owned()),
            ("skip_technical", String::from("true")),
        ];
        self.json(Method::GET, &path, &query, None).await
    }

    /// `getDeviceLogin`: a waiting device sign-in, by the code its device
    /// shows. Any credential may look one up.
    ///
    /// # Errors
    ///
    /// `404` for a code no request has.
    pub async fn device_login(&self, user_code: &str) -> Result<DeviceLogin, SiloError> {
        self.json(
            Method::GET,
            "/auth/device",
            &[("code", user_code.to_owned())],
            None,
        )
        .await
    }

    /// `approveDeviceLogin`: approve a device sign-in as the caller's
    /// account. The device then holds a login session of its own.
    ///
    /// # Errors
    ///
    /// `403` unless the caller is the account's own login session, `404`
    /// for an unknown code, `409` or `410` for one that was decided or
    /// expired.
    pub async fn approve_device(&self, user_code: &str) -> Result<String, SiloError> {
        let body = serde_json::json!({ "code": user_code });
        let decision: Value = self
            .json(Method::POST, "/auth/device/approve", &[], Some(&body))
            .await?;
        Ok(decision
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned())
    }

    /// `markWatched` or `unmarkWatched` for the acting profile; a series or
    /// season marks every episode.
    ///
    /// # Errors
    ///
    /// When Silo refuses: `403` for an API key or a profile the session may
    /// not act for.
    pub async fn set_watched(&self, item_id: &str, watched: bool) -> Result<(), SiloError> {
        let method = if watched {
            Method::POST
        } else {
            Method::DELETE
        };
        let path = format!("/watched/{}", encode(item_id));
        self.send(method, &path, &[], None).await.map(drop)
    }

    /// An artwork URL from a catalog answer, on this server: a path under
    /// `/api/v2/artwork/`, or a URL of the same origin. Anything else is
    /// left alone.
    #[must_use]
    pub fn artwork_url(&self, url: &str) -> Option<String> {
        let origin = reqwest::Url::parse(&self.base).ok()?;
        if url.starts_with("/api/v2/artwork/") && !url.contains("..") {
            let joined = reqwest::Url::parse(&format!("{}{url}", self.base)).ok()?;
            return (joined.origin() == origin.origin()).then(|| joined.to_string());
        }
        let target = reqwest::Url::parse(url).ok()?;
        (target.origin() == origin.origin()).then(|| target.to_string())
    }

    /// Fetch artwork (see [`Silo::artwork_url`]): the bytes and their
    /// content type.
    ///
    /// # Errors
    ///
    /// When the URL isn't Silo artwork, or Silo answers otherwise.
    pub async fn artwork(&self, url: &str) -> Result<(bytes::Bytes, String), SiloError> {
        let Some(target) = self.artwork_url(url) else {
            return Err(SiloError::Unexpected(String::from(
                "artwork outside the Silo server",
            )));
        };
        let res = self
            .http
            .get(&target)
            .timeout(TIMEOUT)
            .header(ACCEPT, "image/*")
            .send()
            .await
            .map_err(|e| SiloError::Unreachable(crate::outbound::describe(&e)))?;
        let status = res.status();
        let content_type = res
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("image/jpeg")
            .to_owned();
        let headers = res.headers().clone();
        let bytes = res
            .bytes()
            .await
            .map_err(|e| SiloError::Unreachable(crate::outbound::describe(&e)))?;
        if !status.is_success() {
            return Err(SiloError::Problem(problem(status, &headers, &bytes)));
        }
        if !content_type.starts_with("image/") {
            return Err(SiloError::Unexpected(String::from(
                "artwork isn't an image",
            )));
        }
        Ok((bytes, content_type))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// One canned answer: request-line needle, status, headers, body.
    pub type Route = (String, u16, Vec<(&'static str, String)>, String);

    /// An HTTP client, with the TLS provider the binary installs at start.
    fn client() -> reqwest::Client {
        if rustls::crypto::ring::default_provider()
            .install_default()
            .is_err()
        {
            tracing::trace!("a provider was installed");
        }
        reqwest::Client::new()
    }

    /// A recorded answer of a local Silo server.
    #[must_use]
    pub fn fixture(name: &str) -> String {
        let path = format!(
            "{}/src/silo/fixtures/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// A one-connection-per-request HTTP server answering each request
    /// with the first route whose needle the request line contains, and
    /// recording the request lines.
    ///
    /// # Errors
    /// When the listener can't bind.
    pub async fn serve(
        routes: Vec<Route>,
    ) -> std::io::Result<(u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&seen);
        tokio::spawn(async move {
            let mut used = vec![false; routes.len()];
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut buf = [0_u8; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(n) if n > 0 => request.extend_from_slice(buf.get(..n).unwrap_or(&[])),
                        _ => break,
                    }
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let line = request.lines().next().unwrap_or_default().to_owned();
                crate::sync::lock(&log).push(request.clone());
                // A route answers once, then the next with the same needle.
                let found = routes.iter().enumerate().find(|(i, (needle, ..))| {
                    line.contains(needle.as_str()) && !used.get(*i).copied().unwrap_or(true)
                });
                let (status, headers, body) = match found {
                    Some((i, (_, status, headers, body))) => {
                        if let Some(slot) = used.get_mut(i) {
                            *slot = true;
                        }
                        (*status, headers.clone(), body.clone())
                    }
                    None => (404, Vec::new(), String::from("{}")),
                };
                let mut head = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
                for (name, value) in headers {
                    for part in [name, ": ", value.as_str(), "\r\n"] {
                        head.push_str(part);
                    }
                }
                head.push_str("\r\n");
                if socket.write_all(head.as_bytes()).await.is_err()
                    || socket.write_all(body.as_bytes()).await.is_err()
                {
                    continue;
                }
                if let Err(e) = socket.shutdown().await {
                    tracing::trace!("{e}");
                }
            }
        });
        Ok((port, seen))
    }

    #[must_use]
    pub fn route(needle: &str, status: u16, body: String) -> Route {
        (needle.to_owned(), status, Vec::new(), body)
    }

    #[test]
    fn resolutions() {
        for (label, four_k) in [
            ("2160p", true),
            ("4320p", true),
            ("4K", true),
            ("1080p", false),
            ("720p", false),
            ("", false),
        ] {
            assert_eq!(is4k_resolution(label), four_k, "{label}");
        }
    }

    #[test]
    fn reads_catalog_items() -> serde_json::Result<()> {
        let page: Page<CatalogItem> = serde_json::from_str(&fixture("admin_catalog_items"))?;
        let by_id = |id: &str| page.items.iter().find(|i| i.content_id == id);
        let inception = by_id("movie-tmdb-27205");
        assert_eq!(
            inception.and_then(CatalogItem::tmdb),
            Some(27205),
            "tmdb id"
        );
        assert_eq!(
            inception.and_then(CatalogItem::imdb),
            Some("tt1375666"),
            "imdb id"
        );
        assert_eq!(
            inception.map(|i| (i.has_standard(), i.has4k())),
            Some((true, true)),
            "two versions"
        );
        let arrival = by_id("local-6f719db26f77b4b984b30fa66b38");
        assert_eq!(
            arrival.map(|i| (i.tmdb(), i.imdb(), i.has4k())),
            Some((None, None, true)),
            "unmatched"
        );
        let series = by_id("series-tvdb-81189");
        assert_eq!(
            series.map(|s| (s.tmdb(), s.tvdb(), s.versions.len())),
            Some((Some(1396), Some(81189), 0)),
            "a series has no files"
        );
        let shared = by_id("episode-tvdb-81189-1-4");
        assert_eq!(
            shared.map(|e| (
                e.series_id.as_deref(),
                e.season_number,
                e.episode_number,
                e.versions.is_empty()
            )),
            Some((Some("series-tvdb-81189"), Some(1), Some(4), true)),
            "the second episode of a two-episode file"
        );
        Ok(())
    }

    #[test]
    fn reads_accounts_and_profiles() -> serde_json::Result<()> {
        let users: Page<AdminUser> = serde_json::from_str(&fixture("admin_users"))?;
        assert_eq!(
            users
                .items
                .iter()
                .map(|u| (u.id.as_str(), u.username.as_str(), u.role.as_str()))
                .collect::<Vec<_>>(),
            vec![("1", "admin", "admin"), ("2", "alice", "user")],
            "accounts"
        );
        let profiles: Page<Profile> = serde_json::from_str(&fixture("admin_user_profiles"))?;
        assert_eq!(
            primary_profile(&profiles.items).map(|p| p.name.as_str()),
            Some("Alice"),
            "the primary profile, not the first listed"
        );
        assert_eq!(primary_profile(&[]), None, "no profiles");
        let login: TokenPair = serde_json::from_str(&fixture("auth_login"))?;
        assert_eq!(
            (
                login.user.id.as_str(),
                login.user.is_admin(),
                login.expires_in
            ),
            ("2", false, 28800),
            "a sign-in"
        );
        let libraries: Page<Library> = serde_json::from_str(&fixture("libraries"))?;
        assert_eq!(
            libraries
                .items
                .iter()
                .filter(|l| l.is_video())
                .map(|l| (l.id.as_str(), l.foreseerr_type()))
                .collect::<Vec<_>>(),
            vec![("1", "movie"), ("2", "show")],
            "video libraries"
        );
        Ok(())
    }

    #[test]
    fn problems_and_addresses() {
        let headers = HeaderMap::new();
        let p = problem(
            StatusCode::UNAUTHORIZED,
            &headers,
            fixture("problem_invalid_token").as_bytes(),
        );
        assert_eq!(
            (p.status, p.code.as_str(), p.detail.as_str()),
            (401, "invalid_token", "Invalid username or password."),
            "problem body"
        );
        let bare = problem(StatusCode::BAD_GATEWAY, &headers, b"<html>");
        assert_eq!(
            (bare.code.as_str(), bare.detail.as_str()),
            ("", ""),
            "no body"
        );
        let silo = serde_json::json!({"ip": "silo.lan", "port": 8090, "useSsl": true, "urlBase": "/silo/"});
        assert_eq!(hostname_of(&silo), "https://silo.lan:8090/silo", "hostname");
        assert_eq!(
            item_url("http://h", "movie-tmdb-603"),
            "http://h/item/movie-tmdb-603",
            "item link"
        );
        let client = Silo::new(client(), "http://h:1/", None);
        assert_eq!(
            client.url(
                "/admin/catalog/items",
                &[
                    ("content_ids", String::from("a b")),
                    ("type", String::from("movie"))
                ]
            ),
            "http://h:1/api/v2/admin/catalog/items?content_ids=a%20b&type=movie",
            "query"
        );
    }

    #[tokio::test]
    async fn pages_and_waits_when_asked() -> anyhow::Result<()> {
        let first = r#"{"items":[{"id":"1","username":"admin","role":"admin","enabled":true}],"page":{"has_more":true,"next_cursor":"abc"}}"#;
        let second = r#"{"items":[{"id":"2","username":"alice","role":"user","enabled":true}],"page":{"has_more":false}}"#;
        let libraries = r#"{"items":[{"id":"1","name":"Movies","type":"movies","enabled":true}]}"#;
        let limited = r#"{"type":"https://siloserver.org/docs/api/v2/problems/rate_limited","title":"Too many requests","status":429,"detail":"Slow down."}"#;
        let (port, seen) = serve(vec![
            (
                String::from("cursor=abc"),
                429,
                vec![("Retry-After", String::from("0"))],
                limited.to_owned(),
            ),
            route("cursor=abc", 200, second.to_owned()),
            route("/api/v2/admin/users?limit=200", 200, first.to_owned()),
            // Unpaged: Silo answers 422 to a `limit` here.
            route("/api/v2/libraries ", 200, libraries.to_owned()),
        ])
        .await?;
        let silo = Silo::new(
            client(),
            &format!("http://127.0.0.1:{port}"),
            Some("sa_key"),
        );
        let users = silo.admin_users().await?;
        assert_eq!(
            users.iter().map(|u| u.id.as_str()).collect::<Vec<_>>(),
            vec!["1", "2"],
            "both pages, after the wait"
        );
        let libraries = silo.libraries().await?;
        assert_eq!(libraries.len(), 1, "the unpaged list, asked for bare");
        let requests = crate::sync::lock(&seen).clone();
        assert_eq!(requests.len(), 4, "the limited page was asked for again");
        assert!(
            requests
                .iter()
                .all(|r| r.contains("authorization: Bearer sa_key")
                    && r.contains("x-silo-device-id: foreseerr")),
            "credential and device on every request"
        );
        Ok(())
    }

    #[tokio::test]
    async fn sign_ins_are_never_replayed() -> anyhow::Result<()> {
        let limited = r#"{"type":"https://siloserver.org/docs/api/v2/problems/rate_limited","title":"Too many requests","status":429}"#;
        let (port, seen) = serve(vec![(
            String::from("/auth/login"),
            429,
            vec![("Retry-After", String::from("0"))],
            limited.to_owned(),
        )])
        .await?;
        let silo = Silo::new(client(), &format!("http://127.0.0.1:{port}"), None);
        let failed = silo.login("a", "b").await;
        assert_eq!(
            failed.as_ref().err().and_then(SiloError::code),
            Some("rate_limited"),
            "the refusal is reported"
        );
        assert_eq!(crate::sync::lock(&seen).len(), 1, "sent once");
        Ok(())
    }
}
