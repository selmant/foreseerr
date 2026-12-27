//! A Radarr or Sonarr on this machine for tests.
//!
//! It has a library that can be listed, looked up, added to and deleted
//! from, and a log of every call. It also takes the webhook notifications
//! of a test, on `/hook`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use base64::prelude::*;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

use crate::db::Db;
use crate::sync::lock;

/// One call: its method, its path with the query (`apikey` left out) and
/// its body.
pub type Call = (String, String, Value);

#[derive(Debug, Default)]
struct Shared {
    titles: Vec<Value>,
    /// Movie or episode files, each naming its title in `movieId` or
    /// `seriesId`.
    files: Vec<Value>,
    episodes: HashMap<i64, Value>,
    calls: Vec<Call>,
    /// Paths (their start) answered with a 503.
    failing: Vec<String>,
    /// The call that waits before it is answered (the start of its path;
    /// none for the whole list), and what for.
    gate: Option<(Option<String>, Arc<Semaphore>)>,
}

/// The server; it runs until the test's runtime ends.
#[derive(Debug, Clone)]
pub struct FakeArr {
    /// Where it listens on 127.0.0.1.
    pub port: u16,
    shared: Arc<Mutex<Shared>>,
}

impl FakeArr {
    /// A server with these titles in its library.
    ///
    /// # Errors
    ///
    /// Fails when no port can be had.
    pub async fn start(titles: Vec<Value>) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let fake = Self {
            port: listener.local_addr()?.port(),
            shared: Arc::default(),
        };
        lock(&fake.shared).titles = titles;
        let server = fake.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let server = server.clone();
                tokio::spawn(async move {
                    if let Err(e) = server.answer(stream).await {
                        tracing::trace!("{e:#}");
                    }
                });
            }
        });
        Ok(fake)
    }

    /// The settings entry of this server as number `id`; one with a
    /// `label` is a labelled server, 0 the default one.
    #[must_use]
    pub fn entry(&self, id: i64, label: Option<&str>) -> Value {
        json!({
            "id": id, "name": format!("Server {id}"), "hostname": "127.0.0.1", "port": self.port,
            "apiKey": format!("key{id}"), "useSsl": false, "baseUrl": "", "is4k": false,
            "isDefault": id == 0, "syncEnabled": true, "activeProfileId": 1,
            "activeDirectory": "/data", "buttonLabel": label,
        })
    }

    /// Replace the library.
    pub fn set_titles(&self, titles: Vec<Value>) {
        lock(&self.shared).titles = titles;
    }

    /// Replace the files of the titles.
    pub fn set_files(&self, files: Vec<Value>) {
        lock(&self.shared).files = files;
    }

    /// The ids of the files still there.
    #[must_use]
    pub fn files(&self) -> Vec<i64> {
        lock(&self.shared)
            .files
            .iter()
            .filter_map(|f| f.get("id").and_then(Value::as_i64))
            .collect()
    }

    /// The episodes of series `id`.
    pub fn set_episodes(&self, id: i64, episodes: Value) {
        lock(&self.shared).episodes.insert(id, episodes);
    }

    /// Answer calls whose path and query start with `path` with an error.
    pub fn fail(&self, path: &str) {
        lock(&self.shared).failing.push(path.to_owned());
    }

    /// Answer every call again.
    pub fn recover(&self) {
        lock(&self.shared).failing.clear();
    }

    /// Forget the calls so far.
    pub fn clear(&self) {
        lock(&self.shared).calls.clear();
    }

    /// Hold the answer to the next whole list until a permit is added.
    #[must_use]
    pub fn hold_list(&self) -> Arc<Semaphore> {
        self.hold_next(None)
    }

    /// Hold the answer to the next call whose path and query start with
    /// `path` until a permit is added. A [`Self::fail`] set by then applies
    /// to it.
    #[must_use]
    pub fn hold(&self, path: &str) -> Arc<Semaphore> {
        self.hold_next(Some(path.to_owned()))
    }

    fn hold_next(&self, path: Option<String>) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        lock(&self.shared).gate = Some((path, Arc::clone(&gate)));
        gate
    }

    /// Whether the call to be held came in.
    #[must_use]
    pub fn holding(&self) -> bool {
        lock(&self.shared).gate.is_none()
    }

    /// Every call so far.
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        lock(&self.shared).calls.clone()
    }

    /// The calls so far that change something, as `METHOD path`.
    #[must_use]
    pub fn writes(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|(method, path, _)| method != "GET" && path != "/hook")
            .map(|(method, path, _)| format!("{method} {path}"))
            .collect()
    }

    /// The notifications it was sent.
    #[must_use]
    pub fn hooks(&self) -> Vec<Value> {
        self.calls()
            .into_iter()
            .filter(|(_, path, _)| path == "/hook")
            .map(|(_, _, body)| body)
            .collect()
    }

    async fn answer(&self, mut stream: TcpStream) -> Result<()> {
        let (method, target, body) = read_request(&mut stream).await?;
        let (status, answer) = self.respond(&method, &target, &body).await;
        let answer = answer.to_string();
        let reply = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
            answer.len()
        );
        stream.write_all(reply.as_bytes()).await?;
        stream.shutdown().await?;
        Ok(())
    }

    async fn respond(&self, method: &str, target: &str, body: &Value) -> (u16, Value) {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        if path == "/api" {
            return (200, json!({ "current": "v3" }));
        }
        let path = path.strip_prefix("/api/v3").unwrap_or(path);
        let query: Vec<&str> = query
            .split('&')
            .filter(|p| !p.is_empty() && !p.starts_with("apikey="))
            .collect();
        let logged = if query.is_empty() {
            path.to_owned()
        } else {
            format!("{path}?{}", query.join("&"))
        };
        let gate = {
            let mut shared = lock(&self.shared);
            shared
                .calls
                .push((method.to_owned(), logged.clone(), body.clone()));
            if shared.fails(&logged) {
                return (503, json!({}));
            }
            let list = matches!(path, "/movie" | "/series") && method == "GET" && query.is_empty();
            let held = shared.gate.as_ref().is_some_and(|(held, _)| {
                held.as_ref()
                    .map_or(list, |held| logged.starts_with(held.as_str()))
            });
            if held {
                shared.gate.take()
            } else {
                None
            }
        };
        // The list as it was asked for, answered only later.
        let answer = lock(&self.shared).library(method, path, &query, body);
        if let Some((_, gate)) = gate {
            if let Ok(permit) = gate.acquire().await {
                permit.forget();
            }
            if lock(&self.shared).fails(&logged) {
                return (503, json!({}));
            }
        }
        answer
    }
}

impl Shared {
    fn fails(&self, logged: &str) -> bool {
        self.failing.iter().any(|p| logged.starts_with(p.as_str()))
    }

    fn library(&mut self, method: &str, path: &str, query: &[&str], body: &Value) -> (u16, Value) {
        let mut parts = path.trim_start_matches('/').split('/');
        let kind = parts.next().unwrap_or_default();
        let rest = parts.next();
        let int = |v: &Value, k: &str| v.get(k).and_then(Value::as_i64);
        let key = match kind {
            "movie" => "tmdbId",
            "series" => "tvdbId",
            "episode" => {
                let id = query
                    .iter()
                    .find_map(|p| p.strip_prefix("seriesId=")?.parse::<i64>().ok());
                let episodes = id.and_then(|id| self.episodes.get(&id));
                return (200, episodes.cloned().unwrap_or_else(|| json!([])));
            }
            "moviefile" => return self.title_files(method, "movieId", rest, query),
            "episodefile" => return self.title_files(method, "seriesId", rest, query),
            "tag" => return (200, json!([])),
            _ => return (200, json!({})),
        };
        match (method, rest) {
            ("GET", Some("lookup")) => {
                let id = query
                    .iter()
                    .find_map(|p| p.strip_prefix("term=")?.rsplit("%3A").next())
                    .and_then(|n| n.rsplit(':').next()?.parse::<i64>().ok());
                let known = self.titles.iter().find(|t| int(t, key) == id).cloned();
                let mut unknown = Map::new();
                unknown.insert(key.to_owned(), json!(id));
                (200, json!([known.unwrap_or(Value::Object(unknown))]))
            }
            ("GET", None) => {
                let wanted = query
                    .iter()
                    .find_map(|p| p.strip_prefix(key)?.strip_prefix('=')?.parse::<i64>().ok());
                let found: Vec<Value> = self
                    .titles
                    .iter()
                    .filter(|t| wanted.is_none() || int(t, key) == wanted)
                    .cloned()
                    .collect();
                (200, Value::Array(found))
            }
            ("GET", Some(id)) => self
                .titles
                .iter()
                .find(|t| int(t, "id").map(|n| n.to_string()).as_deref() == Some(id))
                .map_or((404, json!({})), |t| (200, t.clone())),
            ("DELETE", Some(id)) => {
                if query.contains(&"deleteFiles=true") {
                    let owner = if kind == "movie" {
                        "movieId"
                    } else {
                        "seriesId"
                    };
                    self.files
                        .retain(|f| int(f, owner).map(|n| n.to_string()).as_deref() != Some(id));
                }
                self.titles
                    .retain(|t| int(t, "id").map(|n| n.to_string()).as_deref() != Some(id));
                (200, json!({}))
            }
            // As the real ones do.
            ("POST", None) if self.titles.iter().any(|t| int(t, key) == int(body, key)) => (
                400,
                json!([{ "errorMessage": "This has already been added" }]),
            ),
            ("POST", None) => {
                let mut added = body.as_object().cloned().unwrap_or_default();
                let next = self.titles.iter().filter_map(|t| int(t, "id")).max();
                added.insert(String::from("id"), json!(next.unwrap_or(100) + 1));
                added.insert(String::from("titleSlug"), json!("added"));
                let added = Value::Object(added);
                self.titles.push(added.clone());
                (201, added)
            }
            _ => (200, body.clone()),
        }
    }

    /// `/moviefile` or `/episodefile`: the files of the title `owner` names,
    /// or one of them deleted.
    fn title_files(
        &mut self,
        method: &str,
        owner: &str,
        id: Option<&str>,
        query: &[&str],
    ) -> (u16, Value) {
        let text = |f: &Value, k: &str| f.get(k).and_then(Value::as_i64).map(|n| n.to_string());
        if method == "DELETE" {
            let before = self.files.len();
            self.files
                .retain(|f| f.get(owner).is_none() || text(f, "id").as_deref() != id);
            let status = if self.files.len() < before { 200 } else { 404 };
            return (status, json!({}));
        }
        let title = query
            .iter()
            .find_map(|p| p.strip_prefix(owner)?.strip_prefix('='));
        let found = self
            .files
            .iter()
            .filter(|f| f.get(owner).is_some() && text(f, owner).as_deref() == title)
            .cloned()
            .collect();
        (200, Value::Array(found))
    }
}

async fn read_request(stream: &mut TcpStream) -> Result<(String, String, Value)> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0_u8; 4096];
    let mut wanted: Option<usize> = None;
    while wanted.is_none_or(|w| buf.len() < w) {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(buf.get(..at).unwrap_or_default()).into_owned();
            let length = head
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            wanted = Some(at + 4 + length);
        }
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut line = head.split(' ');
    let method = line.next().unwrap_or_default().to_owned();
    let target = line.next().unwrap_or_default().to_owned();
    Ok((
        method,
        target,
        serde_json::from_str(body).unwrap_or(Value::Null),
    ))
}

/// The `notifications` settings that post each event, with its type, to
/// `fake`'s `/hook`.
#[must_use]
pub fn notifications(fake: &FakeArr) -> Value {
    let template = json!({ "type": "{{notification_type}}", "event": "{{event}}" }).to_string();
    let payload = BASE64_STANDARD.encode(Value::from(template).to_string());
    json!({ "agents": { "webhook": {
        "enabled": true,
        "types": 65535,
        "options": {
            "webhookUrl": format!("http://127.0.0.1:{}/hook", fake.port),
            "jsonPayload": payload,
        },
    } } })
}

/// Wait for what a background task of the code under test brings about.
///
/// # Errors
///
/// Fails when it doesn't happen within five seconds.
pub async fn eventually<F, Fut>(what: &str, mut done: F) -> Result<()>
where
    F: FnMut() -> Fut + Send,
    Fut: Future<Output = Result<bool>> + Send,
{
    for _ in 0..500 {
        if done().await? {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(anyhow!("{what} never happened"))
}

/// Every column of the media rows and their seasons: what describes the
/// default and 4K copies, to compare before and after.
///
/// # Errors
///
/// Fails on database errors.
pub async fn default_copies(db: &Db) -> Result<String> {
    let mut rows = db
        .rows(r#"SELECT * FROM "media" ORDER BY "id""#, &[])
        .await?;
    rows.extend(
        db.rows(r#"SELECT * FROM "season" ORDER BY "id""#, &[])
            .await?,
    );
    Ok(serde_json::to_string_pretty(&rows)?)
}

/// The status rows as `media:server=status`, with the seasons' statuses.
///
/// # Errors
///
/// Fails on database errors.
pub async fn service_rows(db: &Db) -> Result<Vec<String>> {
    let rows = db
        .rows(
            r#"SELECT "mediaId", "serviceId", "status", "seasonStatuses" FROM "media_service_status" ORDER BY "mediaId", "serviceId""#,
            &[],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let int = |k: &str| row.get(k).and_then(Value::as_i64).unwrap_or(-1);
            let seasons = row
                .get("seasonStatuses")
                .and_then(Value::as_str)
                .map(|s| format!(" {s}"))
                .unwrap_or_default();
            format!(
                "{}:{}={}{seasons}",
                int("mediaId"),
                int("serviceId"),
                int("status")
            )
        })
        .collect())
}
