//! The Jellyfin lookups while a server of the title's kind is named.
//!
//! An item then speaks for the title only with a version that is not a
//! named server's (`crate::libraryversions`). And the stored id alone can't
//! say that such a version is gone: Jellyfin shows the versions of a title
//! under the id of whichever sorts first, so a new version can take the
//! stored id away, and with two libraries it can be the id of the named
//! server's copy. So before a title is let go, the other items of the same
//! title are asked too: those a scan would find, in the enabled libraries,
//! and only for the quality that a scan would count them as.
//!
//! The item with the stored id counts as it did before named servers,
//! whatever its library and quality, unless a named version is all it has or
//! can be what gave it this quality.

use std::collections::HashMap;

use serde_json::Value;

use super::{available_or_partial, season_status, AVAILABLE};
use crate::db::MediaRow;
use crate::jellyfin::{Item, JellyfinClient, JfError};
use crate::libraryversions::NamedVersions;
use crate::media::js_string;
use crate::settings::public::truthy;
use crate::settings::Settings;

/// What Jellyfin has of a title in one quality.
#[derive(Debug, Default)]
pub(super) struct Found {
    /// Whether it has the title.
    pub exists: bool,
    /// The available seasons it has, as `merge` takes them.
    pub seasons: Vec<(i64, bool)>,
    /// The available seasons of which it has some episodes only as the
    /// named version, and how many it has otherwise.
    pub short: Vec<(i64, i64)>,
}

/// What a run knows for these lookups.
#[derive(Debug, Default)]
pub(super) struct Named {
    movies: NamedVersions,
    shows: NamedVersions,
    /// Whether 4K movies, and 4K shows, are a quality of their own.
    movies_4k: bool,
    shows_4k: bool,
    /// The ids of the enabled libraries, as the scans take them.
    libraries: Vec<String>,
    /// Every movie or series of those libraries with its provider ids, by
    /// media type, or why it couldn't be had; asked for when a title first
    /// needs it, and once.
    listed: HashMap<String, Result<Vec<Item>, String>>,
    /// By season id.
    seasons: HashMap<String, Season>,
}

/// What an item says of one quality of its title.
#[derive(Debug, Clone, Copy)]
struct Reading {
    /// Whether a version that isn't named is in this quality; `None` when
    /// that can't be told.
    has: Option<bool>,
    /// A named version is, or can be, so an earlier scan may have counted it.
    lent: bool,
    /// The item can't count as it did before named servers: `lent`, or it
    /// has nothing but named versions.
    named: bool,
}

/// The episodes of a Jellyfin season in one quality.
#[derive(Debug, Clone, Copy, Default)]
struct Tally {
    /// How many there are without the named versions.
    episodes: i64,
    /// Some episode has this quality only in a named version.
    named_only: bool,
    /// Some episode can't count as before named servers.
    named: bool,
    /// The quality of some episode isn't known.
    unsure: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct Season {
    /// It has an episode at all.
    any: bool,
    standard: Tally,
    uhd: Tally,
}

impl Season {
    const fn tally(&self, four_k: bool) -> Tally {
        if four_k {
            self.uhd
        } else {
            self.standard
        }
    }
}

/// What the series of a title have shown so far of one of its seasons.
#[derive(Debug)]
struct Wanted {
    number: i64,
    /// Being partly there is less than the season's status says.
    available: bool,
    /// It counts as before named servers.
    settled: bool,
    tally: Tally,
}

impl Wanted {
    const fn exists(&self) -> bool {
        self.settled || self.tally.episodes > 0
    }

    /// Whether another series can still say more.
    const fn open(&self) -> bool {
        !self.exists() || (!self.settled && self.available && self.tally.named_only)
    }
}

fn message(e: JfError) -> String {
    match e {
        JfError::Failed { message, .. } | JfError::Unsure(message) => message,
    }
}

fn unsure() -> String {
    String::from("Jellyfin doesn't say which quality an item has")
}

/// Whether an item is this title.
fn same_title(item: &Item, media: &MediaRow) -> bool {
    let is = |key: &str, id: Option<String>| {
        id.filter(|id| !id.is_empty() && id != "0")
            .is_some_and(|id| item.provider(key) == Some(id.as_str()))
    };
    let tmdb = Some(media.tmdb_id.to_string());
    is("Tmdb", tmdb.clone())
        || is("TheMovieDb", tmdb)
        || is("Imdb", media.imdb_id.clone())
        || (media.media_type == "tv" && is("Tvdb", media.tvdb_id.map(|id| id.to_string())))
}

/// Whether one of these versions is in this quality, by the width a scan
/// tells 4K by; `None` when Jellyfin leaves out what says so.
fn in_quality(versions: &[&Value], four_k: bool) -> Option<bool> {
    let mut known = !versions.is_empty();
    for version in versions {
        let widths: Vec<f64> = version
            .get("MediaStreams")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|s| s.get("Type").and_then(Value::as_str) == Some("Video"))
            .map(|s| s.get("Width").and_then(Value::as_f64).unwrap_or(0.0))
            .filter(|width| *width > 0.0)
            .collect();
        if widths.iter().any(|width| (*width > 2000.0) == four_k) {
            return Some(true);
        }
        known &= !widths.is_empty();
    }
    known.then_some(false)
}

/// How many episodes an item stands for, as the scan counts them.
fn episode_count(episode: &Item) -> i64 {
    match (episode.int("IndexNumber"), episode.int("IndexNumberEnd")) {
        (Some(start), Some(end)) => end - start + 1,
        _ => 1,
    }
}

/// The titles of these libraries; an error when one doesn't answer.
async fn list(
    client: &JellyfinClient,
    libraries: &[String],
    kind: &str,
) -> Result<Vec<Item>, String> {
    let mut items = Vec::new();
    for library in libraries {
        let titles = client.library_titles(library, kind).await.map_err(message);
        items.extend(titles.inspect_err(|e| {
            tracing::warn!(
                label = "AvailabilitySync",
                error_message = %e,
                "Jellyfin didn't list the enabled library {library}. Titles that are gone stay available until it does; sync the libraries in the Jellyfin settings if it was removed.",
            );
        })?);
    }
    Ok(items)
}

impl Named {
    /// `four_k`: whether there is a 4K Radarr, and a 4K Sonarr.
    pub(super) fn of(settings: &Settings, four_k: (bool, bool)) -> Self {
        Self {
            movies: NamedVersions::of(settings, "/radarr"),
            shows: NamedVersions::of(settings, "/sonarr"),
            movies_4k: four_k.0,
            shows_4k: four_k.1,
            libraries: settings
                .get("/jellyfin/libraries")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|library| truthy(library.get("enabled")))
                .map(|library| js_string(library.get("id")).into_owned())
                .collect(),
            ..Self::default()
        }
    }

    const fn versions(&self, movie: bool) -> &NamedVersions {
        if movie {
            &self.movies
        } else {
            &self.shows
        }
    }

    /// Whether these lookups are needed for the title.
    pub(super) fn concerns(&self, media: &MediaRow) -> bool {
        !self.versions(media.media_type == "movie").is_empty()
    }

    /// What an item says of one quality of its title.
    fn read(&self, item: &Item, movie: bool, four_k: bool) -> Reading {
        let (named, others) = self
            .versions(movie)
            .split(item.str("Type"), item.raw("MediaSources"));
        let split = if movie { self.movies_4k } else { self.shows_4k };
        let has = |versions: &[&Value]| {
            if four_k || split {
                in_quality(versions, four_k)
            } else {
                Some(true)
            }
        };
        let only_named = !named.is_empty() && others.is_empty();
        let lent = !named.is_empty() && has(&named) != Some(false);
        Reading {
            has: if only_named {
                Some(false)
            } else {
                has(&others)
            },
            lent,
            named: only_named || lent,
        }
    }

    /// The ids of the title's items in the enabled libraries, without
    /// `known`.
    async fn others(
        &mut self,
        client: &JellyfinClient,
        media: &MediaRow,
        known: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let kind = &media.media_type;
        if !self.listed.contains_key(kind) {
            let listed = list(client, &self.libraries, kind).await;
            self.listed.insert(kind.clone(), listed);
        }
        let Some(listed) = self.listed.get(kind) else {
            return Ok(Vec::new());
        };
        let mut ids: Vec<String> = Vec::new();
        for item in listed.as_ref().map_err(Clone::clone)? {
            let id = item.id();
            if Some(id) != known && same_title(item, media) && !ids.iter().any(|i| i == id) {
                ids.push(id.to_owned());
            }
        }
        Ok(ids)
    }

    async fn season(
        &mut self,
        client: &JellyfinClient,
        series: &str,
        id: &str,
    ) -> Result<Season, String> {
        if let Some(known) = self.seasons.get(id) {
            return Ok(*known);
        }
        let episodes = client.whole_episodes(series, id).await.map_err(message)?;
        let mut season = Season {
            any: !episodes.is_empty(),
            ..Season::default()
        };
        for episode in &episodes {
            for four_k in [false, true] {
                let read = self.read(episode, false, four_k);
                let tally = if four_k {
                    &mut season.uhd
                } else {
                    &mut season.standard
                };
                tally.named |= read.named;
                match read.has {
                    Some(true) => tally.episodes += episode_count(episode),
                    Some(false) => tally.named_only |= read.lent,
                    None => tally.unsure = true,
                }
            }
        }
        self.seasons.insert(id.to_owned(), season);
        Ok(season)
    }

    /// Whether Jellyfin has the title in a version that is not a named
    /// server's, and in which of its available seasons. `key` is the stored
    /// id.
    ///
    /// # Errors
    ///
    /// When an answer is missing: then nothing says the title is gone.
    pub(super) async fn beside(
        &mut self,
        client: &JellyfinClient,
        media: &MediaRow,
        four_k: bool,
        key: &str,
    ) -> Result<Found, String> {
        let stored = match client.whole_items(&[key.to_owned()]).await {
            Ok(items) => items.into_iter().next(),
            // As without named servers, when it doesn't have the id.
            Err(JfError::Failed {
                status: Some(500), ..
            }) => None,
            Err(e) => return Err(message(e)),
        };
        let stored = stored.as_ref();
        if media.media_type == "movie" {
            let exists = self.movie_beside(client, media, four_k, stored).await?;
            return Ok(Found {
                exists,
                ..Found::default()
            });
        }
        self.show_beside(client, media, four_k, stored).await
    }

    async fn movie_beside(
        &mut self,
        client: &JellyfinClient,
        media: &MediaRow,
        four_k: bool,
        stored: Option<&Item>,
    ) -> Result<bool, String> {
        let read = stored.map(|item| self.read(item, true, four_k));
        if read.is_some_and(|read| !read.named || read.has == Some(true)) {
            return Ok(true);
        }
        let mut known = read.is_none_or(|read| read.has.is_some());
        let ids = self.others(client, media, stored.map(Item::id)).await?;
        let items = client.whole_items(&ids).await.map_err(message)?;
        if items.len() < ids.len() {
            return Err(String::from("Jellyfin left out an item it lists"));
        }
        for item in &items {
            match self.read(item, true, four_k).has {
                Some(true) => return Ok(true),
                Some(false) => {}
                None => known = false,
            }
        }
        if known {
            Ok(false)
        } else {
            Err(unsure())
        }
    }

    async fn show_beside(
        &mut self,
        client: &JellyfinClient,
        media: &MediaRow,
        four_k: bool,
        stored: Option<&Item>,
    ) -> Result<Found, String> {
        let known = stored.map(Item::id);
        let mut wanted: Vec<Wanted> = media
            .seasons
            .iter()
            .map(|s| (s.season_number, season_status(s, four_k)))
            .filter(|(_, status)| available_or_partial(*status))
            .map(|(number, status)| Wanted {
                number,
                available: status == AVAILABLE,
                settled: false,
                tally: Tally::default(),
            })
            .collect();
        let mut seen = Vec::new();
        let series: Vec<String> = known.map(str::to_owned).into_iter().collect();
        self.look_at(client, &series, (four_k, true), &mut wanted, &mut seen)
            .await?;
        if !wanted.iter().any(Wanted::exists) || wanted.iter().any(Wanted::open) {
            let others = self.others(client, media, known).await?;
            self.look_at(client, &others, (four_k, false), &mut wanted, &mut seen)
                .await?;
        }
        if wanted.iter().any(|w| !w.exists() && w.tally.unsure) {
            return Err(unsure());
        }
        let mut found = Found {
            exists: wanted.iter().any(Wanted::exists),
            ..Found::default()
        };
        for w in wanted.iter().filter(|w| w.exists()) {
            found.seasons.push((w.number, true));
            if !w.settled && w.tally.named_only && !w.tally.unsure {
                found.short.push((w.number, w.tally.episodes));
            }
        }
        if !found.exists {
            found.exists = self.shows_any(client, known, &seen, four_k).await?;
        }
        Ok(found)
    }

    /// Look for the wanted seasons in some series of the title. `quality`:
    /// 4K or not, and whether they are the stored series. `seen` gets every
    /// season they have, with its series.
    async fn look_at(
        &mut self,
        client: &JellyfinClient,
        series: &[String],
        (four_k, stored): (bool, bool),
        wanted: &mut [Wanted],
        seen: &mut Vec<(String, String)>,
    ) -> Result<(), String> {
        let open: Vec<i64> = wanted
            .iter()
            .filter(|w| w.open())
            .map(|w| w.number)
            .collect();
        for id in series {
            for season in client.whole_seasons(id).await.map_err(message)? {
                seen.push((id.clone(), season.id().to_owned()));
                let number = season.int("IndexNumber").filter(|n| open.contains(n));
                let Some(want) = wanted.iter_mut().find(|w| Some(w.number) == number) else {
                    continue;
                };
                let season = self.season(client, id, season.id()).await?;
                let tally = season.tally(four_k);
                if stored && season.any && !tally.named {
                    want.settled = true;
                    continue;
                }
                want.tally.episodes = want.tally.episodes.max(tally.episodes);
                want.tally.named_only |= tally.named_only;
                want.tally.unsure |= tally.unsure;
            }
        }
        Ok(())
    }

    /// Whether a title without any wanted season is there by the seasons it
    /// has at all. The stored series is while it has no named version, even
    /// without an episode; another one only with an episode in this quality.
    async fn shows_any(
        &mut self,
        client: &JellyfinClient,
        stored: Option<&str>,
        seen: &[(String, String)],
        four_k: bool,
    ) -> Result<bool, String> {
        let mut stored_named = false;
        let mut unknown = false;
        for (series, id) in seen {
            let season = self.season(client, series, id).await?;
            let tally = season.tally(four_k);
            if tally.episodes > 0 {
                return Ok(true);
            }
            unknown |= tally.unsure;
            if stored == Some(series.as_str()) {
                if season.any && !tally.named {
                    return Ok(true);
                }
                stored_named |= tally.named;
            }
        }
        if unknown {
            return Err(unsure());
        }
        Ok(stored.is_some() && !stored_named)
    }
}
