//! A Jellyfin on this machine for tests of the library jobs.
//!
//! It answers the scans' and the availability sync's requests the way
//! Jellyfin 12.4 does: an item's `MediaSources` and `ProviderIds` only when
//! the request's fields name them, one item for all versions of a title,
//! and nothing for the id of a version that isn't the item's first, except
//! where the user's own view of one item is asked for. An item of
//! [`in_library`] is only in that library, one of [`in_box_set`] is
//! replaced by its box set in the lists that don't ask for the films.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::dbtx::scratch::{self, Scratch};
use crate::jobs::JobCtx;
use crate::settings::Settings;
use crate::sync::lock;

/// Held by the tests that run a library scan: a scanner has one run at a
/// time, so the next one started ends it.
pub static SCANS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The version name the tests give their named servers.
pub const DUB: &str = "Türkçe Dublaj";

#[derive(Debug, Default)]
struct Shared {
    items: Vec<Value>,
    calls: Vec<String>,
    /// Texts whose requests are answered with this status.
    failing: Vec<(String, u16)>,
    /// Texts whose requests are answered with this instead.
    replies: Vec<(String, Value)>,
    /// The items of Continue Watching and of Next Up.
    resume: Vec<Value>,
    next_up: Vec<Value>,
}

/// The server; it runs until the test's runtime ends.
#[derive(Debug, Clone)]
pub struct FakeJellyfin {
    port: u16,
    shared: Arc<Mutex<Shared>>,
}

/// The `MediaSources` of a movie or episode with these files (without the
/// extension) in `folder`, each with its width. Jellyfin names a lone
/// source after its file and several after what tells their files apart.
/// Each is an item with the id of its source; the first is the item `id`.
fn sources(id: &str, folder: &str, files: &[(&str, i64)]) -> Value {
    files
        .iter()
        .enumerate()
        .map(|(index, (file, width))| {
            let name = match file.rsplit_once(" - ") {
                Some((_, label)) if files.len() > 1 => label,
                _ => file,
            };
            let id = match index {
                0 => id.to_owned(),
                index => format!("{id}-v{index}"),
            };
            json!({
                "Id": id, "Name": name, "Type": "Default",
                "Path": format!("{folder}/{file}.mkv"),
                "MediaStreams": [{ "Type": "Video", "Width": width }, { "Type": "Audio" }],
            })
        })
        .collect()
}

/// A movie in the folder `title`, with these files and their widths.
#[must_use]
pub fn movie(id: &str, tmdb_id: i64, title: &str, files: &[(&str, i64)]) -> Value {
    json!({
        "Id": id, "Name": title, "Type": "Movie", "LocationType": "FileSystem",
        "DateCreated": "2026-01-02T03:04:05.0000000Z",
        "ProviderIds": { "Tmdb": tmdb_id.to_string() },
        "MediaSources": sources(id, &format!("/media/movies/{title}"), files),
    })
}

/// A series and its seasons: per season the files of each episode, named by
/// what follows `Show - S01E01`.
#[must_use]
pub fn series(id: &str, tmdb_id: i64, seasons: &[&[&[&str]]]) -> Vec<Value> {
    let mut items = vec![json!({
        "Id": id, "Name": "Show", "Type": "Series", "LocationType": "FileSystem",
        "DateCreated": "2026-01-02T03:04:05.0000000Z",
        "ProviderIds": { "Tmdb": tmdb_id.to_string() },
    })];
    for (season, episodes) in (1..).zip(seasons) {
        let season_id = format!("{id}-s{season}");
        items.push(json!({
            "Id": season_id, "Name": format!("Season {season}"), "Type": "Season",
            "SeriesId": id, "IndexNumber": season, "LocationType": "FileSystem",
        }));
        for (episode, files) in (1..).zip(*episodes) {
            let names: Vec<String> = files
                .iter()
                .map(|label| format!("Show - S{season:02}E{episode:02}{label}"))
                .collect();
            let files: Vec<(&str, i64)> = names.iter().map(|n| (n.as_str(), 1920)).collect();
            let episode_id = format!("{season_id}e{episode}");
            items.push(json!({
                "Id": episode_id, "Name": "Episode", "Type": "Episode",
                "SeriesId": id, "SeasonId": season_id, "ParentIndexNumber": season,
                "IndexNumber": episode, "LocationType": "FileSystem",
                "MediaSources": sources(&episode_id, &format!("/media/tv/Show/Season {season:02}"), &files),
            }));
        }
    }
    items
}

fn with(mut item: Value, key: &str, value: Value) -> Value {
    if let Some(map) = item.as_object_mut() {
        map.insert(key.to_owned(), value);
    }
    item
}

/// The version `index` of an item, as Jellyfin shows it by its own id: with
/// its source first and its own position.
#[must_use]
pub fn version_of(item: &Value, index: usize, seconds: i64) -> Value {
    let mut sources = item
        .get("MediaSources")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(moved) = sources.get_mut(..=index) {
        moved.rotate_right(1);
    }
    let id = sources.first().and_then(|s| s.get("Id")).cloned();
    let item = with(item.clone(), "Id", id.unwrap_or_default());
    let item = with(item, "MediaSources", Value::Array(sources));
    with(
        item,
        "UserData",
        json!({ "PlaybackPositionTicks": seconds * 10_000_000, "Played": false }),
    )
}

/// The items in another library than the one that is enabled.
#[must_use]
pub fn in_library(library: &str, items: Vec<Value>) -> Vec<Value> {
    items
        .into_iter()
        .map(|item| with(item, "Library", json!(library)))
        .collect()
}

/// The film in a box set, on a server that groups films into collections.
#[must_use]
pub fn in_box_set(film: Value) -> Value {
    with(film, "BoxSet", json!("set"))
}

/// The items with every video this wide.
#[must_use]
pub fn of_width(width: i64, mut items: Vec<Value>) -> Vec<Value> {
    for item in &mut items {
        let sources = item.get_mut("MediaSources").and_then(Value::as_array_mut);
        for source in sources.into_iter().flatten() {
            *source = with(
                source.take(),
                "MediaStreams",
                json!([{ "Type": "Video", "Width": width }]),
            );
        }
    }
    items
}

impl FakeJellyfin {
    /// A server with these items.
    ///
    /// # Errors
    ///
    /// Fails when no port can be had.
    pub async fn start(items: Vec<Value>) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let fake = Self {
            port: listener.local_addr()?.port(),
            shared: Arc::default(),
        };
        lock(&fake.shared).items = items;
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

    /// Answer the requests that contain `text` with `status`.
    pub fn fail(&self, text: &str, status: u16) {
        lock(&self.shared).failing.push((text.to_owned(), status));
    }

    /// Answer the requests that contain `text` with this body.
    pub fn reply(&self, text: &str, body: Value) {
        lock(&self.shared).replies.push((text.to_owned(), body));
    }

    /// What Continue Watching and Next Up list.
    pub fn watching(&self, resume: Vec<Value>, next_up: Vec<Value>) {
        let mut shared = lock(&self.shared);
        shared.resume = resume;
        shared.next_up = next_up;
    }

    /// The requests so far, sorted (a scan makes two at a time).
    #[must_use]
    pub fn calls(&self) -> Vec<String> {
        let mut calls = lock(&self.shared).calls.clone();
        calls.sort();
        calls
    }

    async fn answer(&self, mut stream: TcpStream) -> Result<()> {
        let mut request = Vec::new();
        let mut chunk = [0_u8; 4096];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            request.extend_from_slice(chunk.get(..n).unwrap_or_default());
        }
        let request = String::from_utf8_lossy(&request);
        let target = request.split(' ').nth(1).unwrap_or_default();
        let (status, answer) = self.respond(target);
        let answer = answer.to_string();
        let reply = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
            answer.len()
        );
        stream.write_all(reply.as_bytes()).await?;
        stream.shutdown().await?;
        Ok(())
    }

    fn respond(&self, target: &str) -> (u16, Value) {
        let mut shared = lock(&self.shared);
        shared.calls.push(target.to_owned());
        if let Some((_, status)) = shared.failing.iter().find(|(t, _)| target.contains(t)) {
            return (*status, json!({}));
        }
        if let Some((_, body)) = shared.replies.iter().find(|(t, _)| target.contains(t)) {
            return (200, body.clone());
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let param = |name: &str| {
            query
                .split('&')
                .filter_map(|p| p.split_once('='))
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.replace("%2C", ","))
        };
        let has = |list: &str, value: &str| list.split(',').any(|v| v == value);
        let is = |item: &Value, key: &str, value: &str| {
            item.get(key).and_then(Value::as_str) == Some(value)
        };
        let own = path
            .strip_prefix("/Users/")
            .and_then(|p| p.split_once("/Items/"))
            .map(|(_, id)| id)
            .filter(|id| *id != "Resume");
        if let Some(id) = own {
            let found = shared.items.iter().find_map(|item| {
                let sources = item.get("MediaSources").and_then(Value::as_array)?;
                let index = sources.iter().position(|source| is(source, "Id", id))?;
                Some(version_of(item, index, 0))
            });
            return found.map_or_else(|| (404, json!({})), |item| (200, item));
        }
        let show = path.strip_prefix("/Shows/").and_then(|p| p.split_once('/'));
        let wanted = |item: &Value| match (path, show) {
            ("/Items", _) => param("ids").map_or_else(
                || {
                    let types = param("IncludeItemTypes").unwrap_or_default();
                    let library = item.get("Library").and_then(Value::as_str).unwrap_or("lib");
                    has(
                        &types,
                        item.get("Type").and_then(Value::as_str).unwrap_or(""),
                    ) && param("ParentId").is_none_or(|parent| parent == library)
                },
                |ids| has(&ids, item.get("Id").and_then(Value::as_str).unwrap_or("")),
            ),
            (_, Some((series, "Seasons"))) => {
                is(item, "Type", "Season") && is(item, "SeriesId", series)
            }
            (_, Some((series, "Episodes"))) => {
                is(item, "Type", "Episode")
                    && is(item, "SeriesId", series)
                    && param("seasonId").is_none_or(|season| is(item, "SeasonId", &season))
            }
            _ => false,
        };
        let fields = param("fields").unwrap_or_default();
        let collapse =
            param("ids").is_none() && param("collapseBoxSetItems").as_deref() != Some("false");
        let (from, all) = match path {
            "/Shows/NextUp" => (&shared.next_up, true),
            path if path.ends_with("/Items/Resume") => (&shared.resume, true),
            _ => (&shared.items, false),
        };
        let items: Vec<Value> = from
            .iter()
            .filter(|item| all || wanted(item))
            .map(|item| {
                if let Some(set) = item.get("BoxSet").filter(|_| collapse) {
                    return json!({ "Id": set, "Name": "Films", "Type": "BoxSet" });
                }
                let mut shown: Map<String, Value> = item.as_object().cloned().unwrap_or_default();
                shown.retain(|key, _| match key.as_str() {
                    "MediaSources" | "ProviderIds" | "DateCreated" => has(&fields, key),
                    "Library" | "BoxSet" => false,
                    _ => true,
                });
                Value::Object(shown)
            })
            .collect();
        drop(shared);
        (
            200,
            json!({ "Items": items, "TotalRecordCount": items.len() }),
        )
    }
}

/// A scratch database and settings with one enabled library of the server.
#[derive(Debug)]
pub struct Kit {
    /// The database, with the admin.
    pub scratch: Scratch,
    /// The server.
    pub jellyfin: FakeJellyfin,
    /// settings.json.
    settings: Value,
    dir: std::path::PathBuf,
}

impl Drop for Kit {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            tracing::trace!("{e}");
        }
    }
}

impl Kit {
    /// With a default Radarr and Sonarr that know none of the titles, and
    /// with a named one of each when `named`.
    ///
    /// # Errors
    ///
    /// Fails when the database or the files can't be made.
    pub async fn new(tag: &str, named: bool, items: Vec<Value>) -> Result<Self> {
        let scratch = scratch::sqlite(tag).await?;
        let admin = r#"INSERT INTO "user" ("id", "email", "avatar", "permissions", "jellyfinUserId", "jellyfinDeviceId") VALUES (1, 'owner@example.test', '', 2, 'admin', 'device')"#;
        scratch.db.execute(admin, &[]).await?;
        let jellyfin = FakeJellyfin::start(items).await?;
        let mut servers =
            vec![json!({ "id": 0, "name": "Main", "isDefault": true, "is4k": false })];
        if named {
            // As typed; the comparison ignores case and extra spaces.
            servers.push(json!({
                "id": 1, "name": "Second", "isDefault": false, "is4k": false,
                "buttonLabel": "türkçe  Dublaj",
            }));
        }
        let settings = json!({
            "main": { "mediaServerType": 2 },
            "jellyfin": {
                "ip": "127.0.0.1", "port": jellyfin.port, "useSsl": false, "urlBase": "",
                "apiKey": "key", "libraries": [
                    { "id": "lib", "name": "All", "enabled": true },
                    { "id": "off", "name": "Off", "enabled": false },
                ],
            },
            "radarr": servers, "sonarr": servers,
        });
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-{tag}-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            scratch,
            jellyfin,
            settings,
            dir,
        })
    }

    /// Replace a section of the settings.
    pub fn set(&mut self, section: &str, value: Value) {
        if let Some(settings) = self.settings.as_object_mut() {
            settings.insert(section.to_owned(), value);
        }
    }

    /// A job over the settings as they are now.
    ///
    /// # Errors
    ///
    /// Fails when the settings can't be saved or read.
    pub fn job(&self) -> Result<JobCtx> {
        std::fs::write(self.dir.join("settings.json"), self.settings.to_string())?;
        let state = crate::state::AppState::for_tests(self.scratch.db.clone(), &self.dir)?;
        let settings = Settings::from_file_value(self.settings.clone(), None)?;
        Ok(JobCtx::new(Arc::new(state), Arc::new(settings)))
    }

    /// Each title as `tmdb id=status/4K status`, then ` season=status`s with
    /// `/4K status` where there is one, a `*` after the titles with a
    /// Jellyfin id.
    ///
    /// # Errors
    ///
    /// Fails on database errors.
    pub async fn titles(&self) -> Result<Vec<String>> {
        let db = &self.scratch.db;
        let rows = db
            .rows(
                r#"SELECT "id" FROM "media" ORDER BY "tmdbId", "mediaType""#,
                &[],
            )
            .await?;
        let mut titles = Vec::new();
        for id in rows
            .iter()
            .filter_map(|r| r.get("id").and_then(Value::as_i64))
        {
            for mut media in db.media_by_ids(&[id], true).await? {
                media.seasons.sort_by_key(|s| s.season_number);
                let mut seasons = String::new();
                for season in &media.seasons {
                    write!(seasons, " {}={}", season.season_number, season.status)?;
                    if season.status4k != 1 {
                        write!(seasons, "/{}", season.status4k)?;
                    }
                }
                let link = if media.jellyfin_media_id.is_some() {
                    "*"
                } else {
                    ""
                };
                titles.push(format!(
                    "{}={}/{}{link}{seasons}",
                    media.tmdb_id, media.status, media.status4k
                ));
            }
        }
        Ok(titles)
    }
}

/// Let the jobs find a show of TMDB with this many episodes per season.
pub fn remember_show(tmdb_id: i64, episodes: &[i64]) {
    let seasons: Vec<Value> = (1..)
        .zip(episodes)
        .map(|(n, count): (i64, _)| json!({ "season_number": n, "episode_count": count }))
        .collect();
    let show = json!({ "id": tmdb_id, "name": "Show", "seasons": seasons });
    let path = format!("/tv/{tmdb_id}");
    let params = [
        ("language", "en"),
        ("append_to_response", "keywords,external_ids"),
    ];
    crate::tmdb::remember_scan_for_tests(&path, &params, show.clone());
    crate::tmdb::remember_for_tests(&path, &params, show);
}
