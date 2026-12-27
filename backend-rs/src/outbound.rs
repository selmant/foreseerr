//! The client for outgoing calls, set up like Node's axios instances: the
//! `network.proxy` settings with their bypass rules, the extra CA file and
//! a `Foreseerr/<version>` user agent.
//!
//! Like Node, the proxy is read once at startup; changing it needs a
//! restart (see `restartFlag`).

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use hyper_util::client::proxy::matcher::Matcher;
use reqwest::header;
use serde_json::Value;

use crate::settings::public::truthy;
use crate::settings::Settings;
use crate::tls::ExtraCa;
use crate::version::AppVersion;

/// A failed outgoing call in plain words, for logs and error messages:
/// the status a server refused it with, a timeout, or the error and its
/// causes.
///
/// The URL reqwest prints after its own message is left out, as axios'
/// message leaves it out: `*arr` and Tautulli URLs carry the API key and
/// others carry tokens.
#[must_use]
pub fn describe(e: &reqwest::Error) -> String {
    if let Some(status) = e.status() {
        return format!("Request failed with status code {}", status.as_u16());
    }
    if e.is_timeout() {
        return String::from("The request timed out");
    }
    let mut message = e.to_string();
    if e.url().is_some() {
        if let Some(at) = message.find(" for url (") {
            message.truncate(at);
        }
    }
    let mut source = std::error::Error::source(e);
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// A failed call's error with the credentials taken out of its URL (see
/// [`redact_url`]), for calls whose URL carries a key or token, so the
/// error can go into an `anyhow` chain that is logged or answered.
#[must_use]
pub fn redact(mut e: reqwest::Error) -> reqwest::Error {
    if let Some(url) = e.url_mut() {
        strip_credentials(url);
    }
    e
}

/// `url` for messages: the scheme, host, port and path, without the
/// query (`apikey`, `token`), user info or fragment.
#[must_use]
pub fn redact_url(url: &str) -> String {
    reqwest::Url::parse(url).map_or_else(
        |_| String::from("(an invalid URL)"),
        |mut url| {
            strip_credentials(&mut url);
            url.to_string()
        },
    )
}

fn strip_credentials(url: &mut reqwest::Url) {
    url.set_query(None);
    url.set_fragment(None);
    // Both fail only for URLs that can't have user info at all.
    url.set_username("").ok();
    url.set_password(None).ok();
}

/// [`describe`] for the first outgoing-call failure in an `anyhow` chain.
#[must_use]
pub fn failure_in(err: &anyhow::Error) -> Option<String> {
    err.chain().find_map(|e| {
        e.downcast_ref::<reqwest::Error>()
            .map(describe)
            .or_else(|| e.downcast_ref::<TimedOut>().map(ToString::to_string))
    })
}

/// Whether a failed call got no answer at all: it timed out or could not
/// connect. An error status is an answer.
#[must_use]
pub fn no_answer(err: &anyhow::Error) -> bool {
    err.chain().any(|e| {
        e.is::<TimedOut>()
            || e.downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.status().is_none())
    })
}

/// [`failure_in`], or the whole chain for any other error.
#[must_use]
pub fn describe_any(err: &anyhow::Error) -> String {
    failure_in(err).unwrap_or_else(|| format!("{err:#}"))
}

/// No answer, or no more of it, within the time a call waits.
#[derive(Debug, Clone, Copy)]
pub struct TimedOut;

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The request timed out")
    }
}

impl std::error::Error for TimedOut {}

tokio::task_local! {
    /// Set while [`send`] runs, which follows an upgrade to https itself.
    static UPGRADES: ();
}

/// reqwest's own redirects, but for the ones [`send`] takes over.
fn redirects() -> reqwest::redirect::Policy {
    let usual = reqwest::redirect::Policy::default();
    reqwest::redirect::Policy::custom(move |attempt| {
        // All of them: a request that already left its host has lost its
        // credentials, and must not get them back.
        let upgrade = attempt
            .previous()
            .iter()
            .all(|from| https_upgrade(from, attempt.url()));
        if upgrade && UPGRADES.try_with(|()| ()).is_ok() {
            attempt.stop()
        } else {
            usual.redirect(attempt)
        }
    })
}

/// Whether `to` is the https side of `from`: the same host, both on their
/// default ports.
fn https_upgrade(from: &reqwest::Url, to: &reqwest::Url) -> bool {
    from.scheme() == "http"
        && to.scheme() == "https"
        && from.host_str() == to.host_str()
        && from.port().is_none()
        && to.port().is_none()
}

/// Send a request that carries credentials in its headers.
///
/// A proxy in front of Jellyfin often redirects http to https. reqwest
/// drops the `Authorization` header there, as for any other host; axios
/// kept it. Here the request is sent again, with all its headers, to the
/// https address of the same host.
///
/// # Errors
///
/// As [`reqwest::RequestBuilder::send`].
pub async fn send(request: reqwest::RequestBuilder) -> reqwest::Result<reqwest::Response> {
    let (client, request) = request.build_split();
    let request = request?;
    // A streamed body can't be sent twice.
    let Some(mut again) = request.try_clone() else {
        return client.execute(request).await;
    };
    let response = UPGRADES.scope((), client.execute(request)).await?;
    let Some(target) = upgrade_target(&response) else {
        return Ok(response);
    };
    let status = response.status().as_u16();
    let post = again.method() == reqwest::Method::POST;
    if status == 303 || (matches!(status, 301 | 302) && post) {
        if again.method() != reqwest::Method::HEAD {
            *again.method_mut() = reqwest::Method::GET;
        }
        *again.body_mut() = None;
        again.headers_mut().remove(header::CONTENT_TYPE);
        again.headers_mut().remove(header::CONTENT_LENGTH);
    }
    *again.url_mut() = target;
    client.execute(again).await
}

/// Where `response` redirects to, when that is its own host's https side.
fn upgrade_target(response: &reqwest::Response) -> Option<reqwest::Url> {
    if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let location = response.headers().get(header::LOCATION)?.to_str().ok()?;
    let target = response.url().join(location).ok()?;
    https_upgrade(response.url(), &target).then_some(target)
}

/// [`send`], waiting at most `wait` for the answer to start. Unlike
/// reqwest's timeout this doesn't end a long download: [`body`] reads it,
/// waiting as long for each part.
///
/// # Errors
///
/// [`TimedOut`], or the call's `reqwest::Error` without credentials.
pub async fn send_within(
    request: reqwest::RequestBuilder,
    wait: Option<Duration>,
) -> Result<reqwest::Response> {
    within(wait, send(request)).await
}

/// The body of an answer from [`send_within`].
///
/// # Errors
///
/// As [`send_within`].
pub async fn body(mut response: reqwest::Response, wait: Option<Duration>) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(part) = within(wait, response.chunk()).await? {
        body.extend_from_slice(&part);
    }
    Ok(body)
}

async fn within<T>(
    wait: Option<Duration>,
    step: impl Future<Output = reqwest::Result<T>> + Send,
) -> Result<T> {
    let done = match wait {
        Some(wait) => tokio::time::timeout(wait, step)
            .await
            .map_err(|_| TimedOut)?,
        None => step.await,
    };
    Ok(done.map_err(redact)?)
}

/// For calls to the metadata services (TMDB, TVDB, `AniList`), which answer
/// in seconds. Requests wait for them under a lock, and nothing ends a
/// handler early, not even its client leaving.
pub const METADATA_TIMEOUT: Duration = Duration::from_mins(1);

/// The longest silence on any call. Only for a server that takes the
/// connection and never answers: calls with a limit of their own have a
/// shorter one, and a slow download keeps going while data arrives.
const SILENCE_TIMEOUT: Duration = Duration::from_mins(10);

/// Build the client.
///
/// # Errors
///
/// Fails when the client can't be built.
pub fn client(
    settings: &Settings,
    version: &AppVersion,
    extra_ca: Option<&Path>,
) -> Result<reqwest::Client> {
    builder(settings, version, extra_ca)?
        .read_timeout(SILENCE_TIMEOUT)
        .build()
        .context("building the outgoing HTTP client")
}

/// The client's builder, for callers that change more (redirects,
/// timeouts) before building.
///
/// # Errors
///
/// Fails when the TLS settings can't be built.
pub fn builder(
    settings: &Settings,
    version: &AppVersion,
    extra_ca: Option<&Path>,
) -> Result<reqwest::ClientBuilder> {
    let mut builder = base(version, extra_ca)?;
    if let Some(proxy) = proxy(settings.get("/network/proxy")) {
        // Instead of the environment's.
        builder = builder.no_proxy().proxy(proxy);
    }
    if let Some(resolver) = crate::dnsresolve::resolver(settings) {
        builder = builder.dns_resolver(resolver);
    }
    Ok(builder)
}

/// What every client has, whatever the settings say.
///
/// That is the user agent, the certificates in the PEM file `extra_ca` (`NODE_EXTRA_CA_CERTS` or
/// `SHADOW_CA_FILE`) besides the system's, the environment's proxy and the
/// redirects [`send`] needs.
///
/// # Errors
///
/// Fails when the TLS settings can't be built.
pub fn base(version: &AppVersion, extra_ca: Option<&Path>) -> Result<reqwest::ClientBuilder> {
    let mut builder = reqwest::Client::builder()
        .user_agent(version.user_agent())
        .redirect(redirects());
    if let Some(extra) = extra_ca.and_then(ExtraCa::load) {
        builder = builder.tls_backend_preconfigured(crate::tls::client_config(&extra)?);
    }
    if let Some(proxy) = env_proxy(|name| std::env::var(name).ok()) {
        builder = builder.proxy(proxy);
    }
    Ok(builder)
}

/// The proxy the variables `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` ask
/// for. reqwest reads them itself, but not every `NO_PROXY` entry axios
/// understood: `*.lan` and `radarr:7878` are honoured here.
fn env_proxy(var: impl Fn(&str) -> Option<String>) -> Option<reqwest::Proxy> {
    let set = |upper: &str, lower: &str| {
        var(upper)
            .or_else(|| var(lower))
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let all = set("ALL_PROXY", "all_proxy");
    let http = set("HTTP_PROXY", "http_proxy").or_else(|| all.clone());
    let https = set("HTTPS_PROXY", "https_proxy").or(all);
    if http.is_none() && https.is_none() {
        return None;
    }
    let (usual, special) = no_proxy_entries(&set("NO_PROXY", "no_proxy").unwrap_or_default());
    // reqwest's own matcher, asked only which targets it leaves alone: a
    // custom proxy doesn't look at `NO_PROXY` itself.
    let usual = Matcher::builder()
        .all("http://proxy.invalid")
        .no(usual)
        .build();
    let direct = move |target: &reqwest::Url| {
        special.iter().any(|entry| entry.matches(target))
            || target
                .as_str()
                .parse()
                .is_ok_and(|uri| usual.intercept(&uri).is_none())
    };
    Some(reqwest::Proxy::custom(move |target: &reqwest::Url| {
        if direct(target) {
            None
        } else if target.scheme() == "https" {
            https.clone()
        } else {
            http.clone()
        }
    }))
}

/// A `NO_PROXY` entry reqwest doesn't understand.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NoProxyEntry {
    /// The host's end when `suffix`, else the domain, whose subdomains
    /// match too as they do in reqwest.
    name: String,
    suffix: bool,
    port: Option<u16>,
}

impl NoProxyEntry {
    fn matches(&self, target: &reqwest::Url) -> bool {
        let host = target.host_str().unwrap_or("").to_ascii_lowercase();
        let named = host
            .strip_suffix(self.name.as_str())
            .is_some_and(|rest| self.suffix || rest.is_empty() || rest.ends_with('.'));
        named
            && self
                .port
                .is_none_or(|port| target.port_or_known_default() == Some(port))
    }
}

/// `NO_PROXY`, separated by commas or spaces: the entries reqwest reads
/// itself, and the others.
fn no_proxy_entries(list: &str) -> (String, Vec<NoProxyEntry>) {
    let mut usual = Vec::new();
    let mut special = Vec::new();
    for entry in list
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|e| !e.is_empty())
    {
        // Another colon in the name makes it an IPv6 address without a
        // port, unless it is in brackets.
        let (name, port) = entry
            .rsplit_once(':')
            .filter(|(name, _)| !name.contains(':') || name.ends_with(']'))
            .and_then(|(name, port)| Some((name, port.parse::<u16>().ok()?)))
            .map_or((entry, None), |(name, port)| (name, Some(port)));
        let wildcard = name.strip_prefix('*').filter(|rest| !rest.is_empty());
        if wildcard.is_none() && port.is_none() {
            usual.push(entry);
            continue;
        }
        let name = wildcard.unwrap_or_else(|| name.trim_start_matches('.'));
        special.push(NoProxyEntry {
            suffix: wildcard.is_some() || name == "*",
            name: name.trim_start_matches('*').to_ascii_lowercase(),
            port,
        });
    }
    (usual.join(","), special)
}

/// `createCustomProxyAgent`: the proxy to use, or none when it is off or
/// misconfigured (Node logs and carries on without one too).
fn proxy(cfg: Option<&Value>) -> Option<reqwest::Proxy> {
    let cfg = cfg?;
    if !truthy(cfg.get("enabled")) {
        return None;
    }
    let hostname = cfg
        .get("hostname")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if hostname.is_empty() {
        tracing::error!("network.proxy is enabled but has no hostname; going without a proxy");
        return None;
    }
    let scheme = if truthy(cfg.get("useSsl")) {
        "https"
    } else {
        "http"
    };
    let port = cfg.get("port").and_then(Value::as_u64).unwrap_or(8080);
    let url = format!("{scheme}://{hostname}:{port}");
    let rules = BypassRules::from_settings(cfg);
    let mut proxy = reqwest::Proxy::custom(move |target: &reqwest::Url| {
        let host = target.host_str().unwrap_or("");
        if rules.bypasses(host) {
            None
        } else {
            Some(url.clone())
        }
    });
    let user = cfg.get("user").and_then(Value::as_str).unwrap_or("");
    let password = cfg.get("password").and_then(Value::as_str).unwrap_or("");
    if !user.is_empty() && !password.is_empty() {
        proxy = proxy.basic_auth(user, password);
    }
    Some(proxy)
}

/// `skipUrl` from `server/utils/customProxyAgent.ts`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BypassRules {
    local_addresses: bool,
    filter: Vec<String>,
}

impl BypassRules {
    fn from_settings(cfg: &Value) -> Self {
        Self {
            local_addresses: truthy(cfg.get("bypassLocalAddresses")),
            filter: cfg
                .get("bypassFilter")
                .and_then(Value::as_str)
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    fn bypasses(&self, hostname: &str) -> bool {
        if self.local_addresses && is_local_address(hostname) {
            return true;
        }
        self.filter.iter().any(|rule| {
            rule.strip_prefix('*')
                .map_or_else(|| hostname == rule, |suffix| hostname.ends_with(suffix))
        })
    }
}

/// `isLocalAddress`: loopback names and the RFC 1918 ranges, by prefix.
fn is_local_address(hostname: &str) -> bool {
    if matches!(hostname, "localhost" | "127.0.0.1" | "::1") {
        return true;
    }
    if hostname.starts_with("10.") || hostname.starts_with("192.168.") {
        return true;
    }
    hostname
        .strip_prefix("172.")
        .and_then(|rest| rest.split_once('.'))
        .and_then(|(second, _)| second.parse::<u8>().ok())
        .is_some_and(|n| (16..=31).contains(&n) && n.to_string().len() == 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_addresses() {
        for host in [
            "localhost",
            "127.0.0.1",
            "::1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.9.9",
            "192.168.1.1",
        ] {
            assert!(is_local_address(host), "{host} is local");
        }
        for host in [
            "172.15.0.1",
            "172.32.0.1",
            "8.8.8.8",
            "example.com",
            "127.0.0.2",
        ] {
            assert!(!is_local_address(host), "{host} is not local");
        }
    }

    #[test]
    fn urls_without_credentials() {
        assert_eq!(
            redact_url("http://user:pass@127.0.0.1:7878/radarr/api/v3/tag?apikey=secret#x"),
            "http://127.0.0.1:7878/radarr/api/v3/tag",
            "query, user info and fragment left out"
        );
        assert_eq!(redact_url("not a url"), "(an invalid URL)", "unparseable");
    }

    #[tokio::test]
    async fn described_failures_leave_the_url_out() -> Result<(), Box<dyn std::error::Error>> {
        let port = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            listener.local_addr()?.port()
        };
        let url = format!("http://u:p@127.0.0.1:{port}/api/v3/tag?apikey=secret-key");
        let e = reqwest::Client::new()
            .get(&url)
            .send()
            .await
            .err()
            .ok_or("nothing listens on the port")?;
        assert!(e.to_string().contains("secret-key"), "reqwest prints it");
        let described = describe(&e);
        assert!(!described.contains("secret-key"), "{described}");
        let redacted = redact(e);
        for text in [format!("{redacted}"), format!("{redacted:?}")] {
            assert!(!text.contains("secret-key"), "{text}");
            assert!(!text.contains("u:p@"), "{text}");
        }
        Ok(())
    }

    /// Answer every connection with `body`, sent with `encoding`, and
    /// report the `Accept-Encoding` each request came with.
    async fn compressing(
        encoding: &'static str,
        body: Vec<u8>,
    ) -> std::io::Result<(u16, tokio::sync::mpsc::UnboundedReceiver<String>)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let (sent, received) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = vec![0_u8; 4096];
                let n = stream.read(&mut request).await.unwrap_or(0);
                let request = String::from_utf8_lossy(request.get(..n).unwrap_or_default());
                let accepted = request
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("accept-encoding:")
                            .map(|v| v.trim().to_owned())
                    })
                    .unwrap_or_default();
                sent.send(accepted).ok();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: {encoding}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).await.ok();
                stream.write_all(&body).await.ok();
            }
        });
        Ok((port, received))
    }

    #[tokio::test]
    async fn decodes_compressed_answers() -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Write;
        let json = br#"{"version":"4.0.0","appName":"Sonarr"}"#;
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(json)?;
        let mut deflate =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        deflate.write_all(json)?;
        let settings = Settings::from_file_value(serde_json::json!({}), None)?;
        let version = AppVersion {
            version: String::from("0.0.0"),
            commit_tag: String::from("local"),
        };
        let client = client(&settings, &version, None)?;
        for (encoding, body) in [("gzip", gzip.finish()?), ("deflate", deflate.finish()?)] {
            let (port, mut accepted) = compressing(encoding, body).await?;
            let response = client
                .get(format!("http://127.0.0.1:{port}/api/v3/system/status"))
                .send()
                .await?;
            for stale in [header::CONTENT_ENCODING, header::CONTENT_LENGTH] {
                assert!(
                    response.headers().get(&stale).is_none(),
                    "{encoding}: no {stale} for the decoded body"
                );
            }
            let value: Value = response.json().await?;
            assert_eq!(
                value.get("appName"),
                Some(&Value::from("Sonarr")),
                "{encoding}"
            );
            let accepted = accepted.recv().await.unwrap_or_default();
            for offered in ["gzip", "deflate", "br"] {
                assert!(accepted.contains(offered), "{offered} offered: {accepted}");
            }
        }
        Ok(())
    }

    fn version() -> AppVersion {
        AppVersion {
            version: String::from("0.0.0"),
            commit_tag: String::from("local"),
        }
    }

    /// One HTTP request's head and body, then `answer`.
    async fn serve_one(
        mut stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
        answer: &str,
    ) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut request = vec![0_u8; 8192];
        let n = stream.read(&mut request).await.unwrap_or(0);
        stream.write_all(answer.as_bytes()).await.ok();
        stream.shutdown().await.ok();
        String::from_utf8_lossy(request.get(..n).unwrap_or_default()).into_owned()
    }

    /// Stands in for ports 80 and 443 of `jf.test` as a client's proxy:
    /// http is redirected to `location`, https answers 200 with
    /// `certificate`. Reports the requests of both.
    async fn redirecting_site(
        certificate: &crate::tls::testcert::Made,
        status: u16,
        location: &'static str,
    ) -> Result<(u16, tokio::sync::mpsc::UnboundedReceiver<String>)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let acceptor = certificate.acceptor()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let (sent, received) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut start = [0_u8; 7];
                if !matches!(stream.peek(&mut start).await, Ok(7)) {
                    continue;
                }
                if &start != b"CONNECT" {
                    let answer = format!(
                        "HTTP/1.1 {status} Moved\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    sent.send(serve_one(stream, &answer).await).ok();
                    continue;
                }
                let mut connect = [0_u8; 1024];
                assert!(stream.read(&mut connect).await.is_ok(), "CONNECT");
                stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.ok();
                if let Ok(stream) = acceptor.accept(stream).await {
                    let answer =
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    sent.send(serve_one(stream, answer).await).ok();
                }
            }
        });
        Ok((port, received))
    }

    /// The https request that follows a login POST to `http://jf.test`.
    async fn after_redirect(status: u16, location: &'static str) -> Result<String> {
        crate::install_tls_provider();
        // Also shows a client trusting a server's own CA certificate.
        let certificate = crate::tls::testcert::make(crate::tls::testcert::plain("*.test"))?;
        let file = std::env::temp_dir().join(format!(
            "foreseerr-redirect-{}-{status}-{}.pem",
            std::process::id(),
            location.len()
        ));
        std::fs::write(&file, certificate.pem())?;
        let (port, mut requests) = redirecting_site(&certificate, status, location).await?;
        let client = base(&version(), Some(&file))?
            .no_proxy()
            .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{port}"))?)
            .build()?;
        std::fs::remove_file(&file)?;
        let request = client
            .post("http://jf.test/Users/AuthenticateByName")
            .header(header::AUTHORIZATION, "MediaBrowser Token=\"t\"")
            .body("the body");
        let answer = send(request).await?;
        assert_eq!(answer.status().as_u16(), 200, "the https side answers");
        requests.recv().await.context("the http request")?;
        Ok(requests
            .recv()
            .await
            .context("the https request")?
            .to_lowercase())
    }

    #[tokio::test]
    async fn credentials_survive_the_redirect_to_https() -> Result<()> {
        let kept = after_redirect(308, "https://jf.test/Users/AuthenticateByName").await?;
        assert!(kept.starts_with("post /users/"), "{kept}");
        assert!(kept.contains("authorization: mediabrowser"), "{kept}");
        assert!(kept.ends_with("the body"), "{kept}");
        let get = after_redirect(301, "https://jf.test/").await?;
        assert!(get.starts_with("get / "), "a 301 turns into a GET: {get}");
        assert!(get.contains("authorization: mediabrowser"), "{get}");
        assert!(!get.contains("the body"), "{get}");
        Ok(())
    }

    #[tokio::test]
    async fn credentials_stay_with_their_host() -> Result<()> {
        for elsewhere in ["https://other.test/", "https://jf.test:8443/"] {
            let request = after_redirect(307, elsewhere).await?;
            assert!(!request.contains("authorization"), "{elsewhere}: {request}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_long_download_outlives_the_wait() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/movie", listener.local_addr()?);
        tokio::spawn(async move {
            // The first answer keeps coming, the second stops, the third
            // never starts.
            for parts in [6, 1, 0] {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut request = [0_u8; 1024];
                    assert!(stream.read(&mut request).await.is_ok(), "request");
                    for part in 0..parts {
                        if part == 0 {
                            let head =
                                "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n";
                            stream.write_all(head.as_bytes()).await.ok();
                        }
                        stream.write_all(b"x").await.ok();
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    tokio::time::sleep(Duration::from_secs(5)).await;
                });
            }
        });
        let wait = Some(Duration::from_millis(800));
        let client = reqwest::Client::builder().no_proxy().build()?;
        let answer = send_within(client.get(&url), wait).await?;
        assert_eq!(body(answer, wait).await?, b"xxxxxx", "longer than the wait");
        let answer = send_within(client.get(&url), wait).await?;
        let stalled = body(answer, wait).await.err().context("it stalls")?;
        assert_eq!(describe_any(&stalled), "The request timed out", "stalled");
        let silent = send_within(client.get(&url), wait).await;
        let silent = silent.err().context("no answer")?;
        assert_eq!(describe_any(&silent), "The request timed out", "silent");
        Ok(())
    }

    #[tokio::test]
    async fn no_proxy_entries_keep_local_calls_off_the_proxy() -> Result<()> {
        let listen = || tokio::net::TcpListener::bind("127.0.0.1:0");
        let (site, proxy) = (listen().await?, listen().await?);
        let port = site.local_addr()?.port();
        let proxy_url = format!("127.0.0.1:{}", proxy.local_addr()?.port());
        for (listener, name) in [(site, "site"), (proxy, "proxy")] {
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let answer = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{name}",
                        name.len()
                    );
                    serve_one(stream, &answer).await;
                }
            });
        }
        let no_proxy = format!("*.lan radarr:{port},sonarr:1, plain.home,10.0.0.0/8");
        let proxy = env_proxy(|name| match name {
            "HTTP_PROXY" => Some(proxy_url.clone()),
            "no_proxy" => Some(no_proxy.clone()),
            _ => None,
        })
        .context("a proxy is set")?;
        let local = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
        let mut builder = reqwest::Client::builder().no_proxy().proxy(proxy);
        for host in [
            "jellyfin.lan",
            "radarr",
            "sonarr",
            "plain.home",
            "public.test",
        ] {
            builder = builder.resolve(host, local);
        }
        let client = builder.build()?;
        for (host, through) in [
            ("jellyfin.lan", "site"),
            ("radarr", "site"),
            ("sonarr", "proxy"),
            ("plain.home", "site"),
            ("public.test", "proxy"),
        ] {
            let answer = client.get(format!("http://{host}:{port}/")).send().await?;
            assert_eq!(answer.text().await?, through, "{host}");
        }
        assert_eq!(
            no_proxy_entries(&no_proxy).0,
            "plain.home,10.0.0.0/8",
            "reqwest reads the rest, ranges included"
        );
        assert!(env_proxy(|_| None).is_none(), "no proxy set");
        Ok(())
    }

    #[test]
    fn bypass_filter() {
        let rules = BypassRules {
            local_addresses: false,
            filter: vec![String::from("*.internal"), String::from("plex.example")],
        };
        assert!(rules.bypasses("sonarr.internal"), "wildcard suffix");
        assert!(rules.bypasses("plex.example"), "exact host");
        assert!(!rules.bypasses("plex.example.com"), "exact host only");
        assert!(!rules.bypasses("10.0.0.1"), "local addresses off");
    }
}
