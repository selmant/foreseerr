//! Finding real candidates for a plan.
//!
//! Sources: TMDB (the model's title ideas, recommendations for the seed and
//! liked titles, discover by genre and keyword), `AniList` for anime, the
//! person's Trakt recommendations (with their consent), and `SearXNG`
//! snippets for the ranker.
//!
//! Everything a candidate needs for ranking and display comes from TMDB,
//! so a title the model made up never reaches the results.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::hash::BuildHasher;

use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use super::prompts::{CandidateLine, Idea, Plan};
use crate::ai::clip;
use crate::concurrency::map_with_concurrency;
use crate::jellyfin::{join_all, Job};
use crate::mappinglayer::{discover::tmdb_for_anilist, Ctx as MapCtx, MediaType};
use crate::requesttargets;
use crate::serviceslot::Slot;
use crate::settings::Settings;
use crate::state::AppState;
use std::time::Duration;

/// The most candidates handed to the ranker.
pub const MAX_CANDIDATES: usize = 70;
/// TMDB answers cached this long (seconds) for these lookups.
const TTL: u64 = 6 * 3600;
/// `AniList` genre names (the only values its `genre_in` accepts).
const ANILIST_GENRES: [&str; 18] = [
    "Action",
    "Adventure",
    "Comedy",
    "Drama",
    "Ecchi",
    "Fantasy",
    "Horror",
    "Mahou Shoujo",
    "Mecha",
    "Music",
    "Mystery",
    "Psychological",
    "Romance",
    "Sci-Fi",
    "Slice of Life",
    "Sports",
    "Supernatural",
    "Thriller",
];

/// A title's identity.
pub type Key = (&'static str, i64);

/// The canonical `movie` / `tv` name.
#[must_use]
pub fn kind_of(text: &str) -> &'static str {
    if text == "tv" || text == "show" || text == "shows" {
        "tv"
    } else {
        "movie"
    }
}

/// One real title the ranker may pick.
#[derive(Debug, Clone)]
pub struct Candidate {
    /// `movie` or `tv`.
    pub media_type: &'static str,
    /// TMDB id.
    pub tmdb_id: i64,
    /// Title.
    pub title: String,
    /// Release year.
    pub year: Option<i64>,
    /// Genre ids.
    pub genre_ids: Vec<i64>,
    /// TMDB rating.
    pub rating: Option<f64>,
    /// Original language.
    pub language: String,
    /// Where it came from.
    pub source: &'static str,
    /// TMDB's result, slimmed to what a title card needs.
    pub tmdb: Value,
    /// TMDB flags it adult; only users who show adult content get it.
    pub adult: bool,
}

impl Candidate {
    /// Its key.
    #[must_use]
    pub const fn key(&self) -> Key {
        (self.media_type, self.tmdb_id)
    }

    /// Its reference for the ranker (`m603`, `t1399`).
    #[must_use]
    pub fn reference(&self) -> String {
        let prefix = if self.media_type == "tv" { 't' } else { 'm' };
        format!("{prefix}{}", self.tmdb_id)
    }

    /// Whether it's anime (Japanese animation).
    #[must_use]
    pub fn is_anime(&self) -> bool {
        self.language == "ja" && self.genre_ids.contains(&ANIMATION)
    }

    /// The ranker's line for it.
    #[must_use]
    pub fn line(&self, genres: &Genres) -> CandidateLine {
        CandidateLine {
            reference: self.reference(),
            title: self.title.clone(),
            year: self.year,
            genres: self
                .genre_ids
                .iter()
                .filter_map(|id| genres.name(*id))
                .map(str::to_owned)
                .collect(),
            rating: self.rating,
            overview: clip(
                self.tmdb
                    .get("overview")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim(),
                220,
            ),
            source: self.source,
        }
    }
}

/// TMDB's Animation genre.
const ANIMATION: i64 = 16;

/// TMDB's genres for movies and TV, by id and by name.
#[derive(Debug, Clone, Default)]
pub struct Genres {
    names: HashMap<i64, String>,
    movie: HashMap<String, i64>,
    tv: HashMap<String, i64>,
}

impl Genres {
    /// Load both lists (in English, so the model's names match).
    pub async fn load(state: &AppState) -> Self {
        let mut out = Self::default();
        for kind in ["movie", "tv"] {
            let list = state.tmdb.genres(kind, "en").await.unwrap_or_default();
            for g in list {
                let (Some(id), Some(name)) = (
                    g.get("id").and_then(Value::as_i64),
                    g.get("name").and_then(Value::as_str),
                ) else {
                    continue;
                };
                out.names.insert(id, name.to_owned());
                let by_name = if kind == "tv" {
                    &mut out.tv
                } else {
                    &mut out.movie
                };
                by_name.insert(name.to_lowercase(), id);
            }
        }
        out
    }

    /// Every genre name, for the plan prompt.
    #[must_use]
    pub fn all_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.names.values().cloned().collect();
        names.sort();
        names.dedup();
        names
    }

    /// A genre's name.
    #[must_use]
    pub fn name(&self, id: i64) -> Option<&str> {
        self.names.get(&id).map(String::as_str)
    }

    /// The ids of these names for one kind. TV merges some movie genres
    /// ("Action & Adventure"), so a name also matches the TV genre it's
    /// part of.
    #[must_use]
    pub fn ids(&self, kind: &str, names: &[String]) -> Vec<i64> {
        let map = if kind == "tv" { &self.tv } else { &self.movie };
        let mut out = Vec::new();
        for name in names {
            let wanted = name.trim().to_lowercase();
            let found = map.get(&wanted).copied().or_else(|| {
                map.iter()
                    .find(|(k, _)| k.split(" & ").any(|part| part == wanted))
                    .map(|(_, id)| *id)
            });
            if let Some(id) = found {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
        out
    }
}

fn year_of(v: &Value) -> Option<i64> {
    ["release_date", "first_air_date"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .and_then(|d| d.get(..4))
        .and_then(|y| y.parse().ok())
}

const KEEP: [&str; 18] = [
    "id",
    "title",
    "name",
    "original_title",
    "original_name",
    "original_language",
    "origin_country",
    "poster_path",
    "backdrop_path",
    "release_date",
    "first_air_date",
    "vote_average",
    "vote_count",
    "popularity",
    "genre_ids",
    "overview",
    "adult",
    "video",
];

/// A TMDB search result or details answer as a search-result-shaped
/// candidate.
#[must_use]
pub fn candidate(v: &Value, media_type: &'static str, source: &'static str) -> Option<Candidate> {
    let tmdb_id = v.get("id").and_then(Value::as_i64)?;
    let title = v
        .get(if media_type == "tv" { "name" } else { "title" })
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())?
        .to_owned();
    let genre_ids: Vec<i64> = v
        .get("genre_ids")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .or_else(|| {
            v.get("genres").and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(|g| g.get("id").and_then(Value::as_i64))
                    .collect()
            })
        })
        .unwrap_or_default();
    let mut slim = Map::new();
    if let Some(obj) = v.as_object() {
        for key in KEEP {
            if let Some(value) = obj.get(key) {
                slim.insert(key.to_owned(), value.clone());
            }
        }
    }
    slim.insert(
        String::from("genre_ids"),
        Value::Array(genre_ids.iter().map(|id| Value::from(*id)).collect()),
    );
    slim.insert(String::from("media_type"), Value::from(media_type));
    Some(Candidate {
        media_type,
        tmdb_id,
        title,
        year: year_of(v),
        genre_ids,
        rating: v.get("vote_average").and_then(Value::as_f64),
        language: v
            .get("original_language")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        source,
        tmdb: Value::Object(slim),
        adult: v.get("adult").and_then(Value::as_bool) == Some(true),
    })
}

fn results(v: &Value) -> Vec<Value> {
    v.get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// A title as compared: letters and digits only, without accents, so `WALL-E`
/// finds `WALL·E` and `Shogun` finds `Shōgun`.
fn plain(title: &str) -> String {
    title
        .nfd()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        // Put back the marks that make another letter, as in Japanese.
        .nfc()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether a TMDB title goes by this name, translated or original.
#[must_use]
pub fn is_named(v: &Value, title: &str) -> bool {
    let wanted = plain(title);
    !wanted.is_empty()
        && ["title", "name", "original_title", "original_name"]
            .iter()
            .filter_map(|k| v.get(*k).and_then(Value::as_str))
            .any(|t| plain(t) == wanted)
}

/// Whether a TMDB year fits the one the model gave, which may be a little off.
#[must_use]
pub fn is_near(wanted: Option<i64>, found: Option<i64>) -> bool {
    wanted.is_none_or(|w| found.is_some_and(|f| w.abs_diff(f) <= 2))
}

/// The TMDB match for a title (and year): the exact title match closest to
/// that year if it is near, else the best result in that year, else the best
/// in any.
pub async fn search_title(
    state: &AppState,
    language: &str,
    title: &str,
    year: Option<i64>,
    media_type: &'static str,
    source: &'static str,
    show_adult: bool,
) -> Option<Candidate> {
    let path = format!("/search/{media_type}");
    let year_key = if media_type == "tv" {
        "first_air_date_year"
    } else {
        "primary_release_year"
    };
    let mut attempts: Vec<Option<i64>> = vec![year];
    if year.is_some() {
        attempts.push(None);
    }
    // The model may have the year slightly wrong, so an exact match near it
    // beats a loose one in that year. One from another time is likely another
    // title, and TMDB just spells the wanted one differently.
    let mut top = None;
    for y in attempts {
        let mut params: Vec<(&str, String)> = vec![
            ("query", title.to_owned()),
            ("page", String::from("1")),
            ("include_adult", show_adult.to_string()),
            ("language", language.to_owned()),
        ];
        if let Some(y) = y {
            params.push((year_key, y.to_string()));
        }
        let Ok(answer) = state.tmdb.raw(&path, &params, TTL).await else {
            continue;
        };
        let found = results(&answer);
        let exact =
            found
                .iter()
                .filter(|r| is_named(r, title))
                .min_by_key(|r| match (year, year_of(r)) {
                    (Some(wanted), Some(y)) => wanted.abs_diff(y),
                    (Some(_), None) => u64::MAX,
                    (None, _) => 0,
                });
        let near = exact.is_some_and(|r| is_near(year, year_of(r)));
        let best = exact
            .or_else(|| found.first())
            .and_then(|r| candidate(r, media_type, source));
        if near && best.is_some() {
            return best;
        }
        top = top.or(best);
    }
    top
}

async fn title_list(
    state: &AppState,
    language: &str,
    key: Key,
    list: &str,
    take: usize,
    source: &'static str,
) -> Vec<Candidate> {
    let (kind, id) = key;
    state
        .tmdb
        .title_list(kind, id, list, 1, language)
        .await
        .map(|v| {
            results(&v)
                .iter()
                .take(take)
                .filter_map(|r| candidate(r, kind, source))
                .collect()
        })
        .unwrap_or_default()
}

async fn keyword_ids(state: &AppState, keywords: &[String]) -> Vec<i64> {
    let found = map_with_concurrency(
        keywords.iter().take(6).cloned().collect(),
        4,
        |kw: String| async move {
            let answer = state.tmdb.search_plain("keyword", &kw, 1).await.ok()?;
            let list = results(&answer);
            let wanted = kw.trim().to_lowercase();
            list.iter()
                .find(|k| {
                    k.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.to_lowercase() == wanted)
                })
                .or_else(|| list.first())
                .and_then(|k| k.get("id").and_then(Value::as_i64))
        },
    )
    .await;
    let mut ids: Vec<i64> = found.into_iter().flatten().collect();
    ids.dedup();
    ids
}

/// What to discover on TMDB for one kind.
#[derive(Debug, Clone)]
struct DiscoverQuery {
    kind: &'static str,
    genres: Vec<i64>,
    keywords: Vec<i64>,
    years: (Option<i64>, Option<i64>),
    anime: bool,
    show_adult: bool,
}

async fn discover(state: &AppState, language: &str, q: DiscoverQuery) -> Vec<Candidate> {
    let date = if q.kind == "tv" {
        "first_air_date"
    } else {
        "primary_release_date"
    };
    let mut genres = q.genres.clone();
    if q.anime && !genres.contains(&ANIMATION) {
        genres.push(ANIMATION);
    }
    let mut out: Vec<Candidate> = Vec::new();
    // All genres first (closest to the request), then any of them when
    // that finds too little.
    for joiner in [",", "|"] {
        if joiner == "|" && (genres.len() < 2 || out.len() >= 10) {
            break;
        }
        let mut params: Vec<(&str, String)> = vec![
            ("page", String::from("1")),
            ("language", language.to_owned()),
            ("include_adult", q.show_adult.to_string()),
            ("sort_by", String::from("popularity.desc")),
            (
                "vote_count.gte",
                String::from(if q.kind == "tv" { "60" } else { "150" }),
            ),
            ("vote_average.gte", String::from("6.2")),
        ];
        if !genres.is_empty() {
            params.push((
                "with_genres",
                genres
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(joiner),
            ));
        }
        if !q.keywords.is_empty() {
            params.push((
                "with_keywords",
                q.keywords
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join("|"),
            ));
        }
        if q.anime {
            params.push(("with_original_language", String::from("ja")));
        }
        let gte = format!("{date}.gte");
        let lte = format!("{date}.lte");
        if let Some(from) = q.years.0 {
            params.push((gte.as_str(), format!("{from}-01-01")));
        }
        if let Some(to) = q.years.1 {
            params.push((lte.as_str(), format!("{to}-12-31")));
        }
        let path = format!("/discover/{}", q.kind);
        if let Ok(answer) = state.tmdb.raw(&path, &params, TTL).await {
            out.extend(
                results(&answer)
                    .iter()
                    .filter_map(|r| candidate(r, q.kind, "discover")),
            );
        }
    }
    out
}

async fn summary(
    state: &AppState,
    language: &str,
    key: Key,
    source: &'static str,
) -> Option<Candidate> {
    let v = state
        .tmdb
        .title_summary(key.0, key.1, language)
        .await
        .ok()?;
    candidate(&v, key.0, source)
}

async fn anilist(
    state: &AppState,
    settings: &Settings,
    language: &str,
    plan: &Plan,
    show_adult: bool,
) -> Vec<Candidate> {
    let genres: Vec<String> = plan
        .genres
        .iter()
        .filter_map(|g| {
            let g = g.trim();
            let alias = match g.to_lowercase().as_str() {
                "science fiction" | "sci-fi & fantasy" => Some("Sci-Fi"),
                "action & adventure" => Some("Action"),
                _ => None,
            };
            alias.or_else(|| {
                ANILIST_GENRES
                    .iter()
                    .copied()
                    .find(|a| a.eq_ignore_ascii_case(g))
            })
        })
        .map(str::to_owned)
        .take(3)
        .collect();
    let client = crate::anilist::Anilist::new(&state.outbound, None);
    let Ok(media) = client
        .search_media(
            &genres,
            &[],
            None,
            (plan.year_from, plan.year_to),
            15,
            show_adult,
        )
        .await
    else {
        return Vec::new();
    };
    let ctx = MapCtx::with_settings(state, settings);
    let ctx = &ctx;
    let mapped = map_with_concurrency(media, 4, |m: Value| async move {
        let id = m.get("id").and_then(Value::as_i64)?;
        let anilist_adult = m.get("isAdult").and_then(Value::as_bool) == Some(true);
        let hint = m
            .pointer("/title/english")
            .and_then(Value::as_str)
            .or_else(|| m.pointer("/title/romaji").and_then(Value::as_str))
            .map(str::to_owned);
        let (tmdb_id, kind) = tmdb_for_anilist(ctx, id, None, hint.as_deref(), Some(&m), false)
            .await
            .ok()
            .flatten()?;
        let kind = match kind {
            MediaType::Movie => "movie",
            MediaType::Tv => "tv",
        };
        let mut c = summary(state, language, (kind, tmdb_id), "anilist").await?;
        // AniList's own flag counts too, here and on the saved pick.
        if anilist_adult {
            c.adult = true;
            if let Some(obj) = c.tmdb.as_object_mut() {
                obj.insert(String::from("adult"), Value::Bool(true));
            }
        }
        Some(c)
    })
    .await;
    mapped.into_iter().flatten().collect()
}

async fn trakt(
    state: &AppState,
    settings: &Settings,
    user_id: i64,
    language: &str,
) -> Vec<Candidate> {
    let Ok(client) = crate::mediaactions::trakt::user_client(state, settings, user_id).await else {
        return Vec::new();
    };
    let mut keys: Vec<Key> = Vec::new();
    for kind in ["movie", "tv"] {
        let Ok(items) = client.recommendations(kind, true, false, "min").await else {
            continue;
        };
        keys.extend(
            items
                .iter()
                .filter_map(|i| i.get("tmdbId").and_then(Value::as_i64))
                .take(8)
                .map(|id| (kind_of(kind), id)),
        );
    }
    map_with_concurrency(keys, 4, |key: Key| async move {
        summary(state, language, key, "trakt").await
    })
    .await
    .into_iter()
    .flatten()
    .collect()
}

/// Web research is always attempted when configured, even if the model
/// forgets to supply queries. The summary already reflects the user's taste.
fn web_queries(plan: &Plan, sources: &Sources) -> Vec<String> {
    if sources.searxng.is_none() {
        return Vec::new();
    }
    let mut queries = Vec::new();
    for q in &plan.web_queries {
        let q = clip(q.trim(), 240);
        if !q.is_empty()
            && !queries
                .iter()
                .any(|old: &String| old.eq_ignore_ascii_case(&q))
        {
            queries.push(q);
        }
        if queries.len() == super::prompts::MAX_WEB_QUERIES {
            break;
        }
    }
    if queries.is_empty() {
        let topics = plan
            .genres
            .iter()
            .chain(&plan.keywords)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        let topic = if plan.summary.trim().is_empty() {
            topics.trim()
        } else {
            plan.summary.trim()
        };
        let media = match (sources.anime_only || plan.anime, sources.only) {
            (true, _) => "anime",
            (false, Some("movie")) => "movie",
            (false, Some("tv")) => "TV series",
            (false, Some(_) | None) => "movie and TV series",
        };
        queries.push(
            format!("{} {media} recommendations", clip(topic, 200))
                .trim()
                .to_owned(),
        );
    }
    queries
}

async fn web(client: &reqwest::Client, url: &str, queries: &[String]) -> Vec<String> {
    let results = map_with_concurrency(
        queries
            .iter()
            .take(super::prompts::MAX_WEB_QUERIES)
            .cloned()
            .collect(),
        super::prompts::MAX_WEB_QUERIES,
        |q: String| async move {
            match crate::searxng::search(client, url, &q, 6).await {
                Ok(hits) => hits,
                Err(e) => {
                    tracing::warn!("AI recommendation web search failed: {}", e.0);
                    Vec::new()
                }
            }
        },
    )
    .await;
    results
        .into_iter()
        .flatten()
        .map(|hit| {
            let host = reqwest::Url::parse(&hit.url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_default();
            format!(
                "{} — {} ({host})",
                clip(hit.title.trim(), 120),
                clip(hit.snippet.trim(), 240)
            )
        })
        .collect()
}

/// What to look up besides the plan.
#[derive(Debug, Clone, Default)]
pub struct Sources {
    /// The seed title, for "more like this".
    pub seed: Option<Key>,
    /// Titles they liked (most recent first).
    pub liked: Vec<Key>,
    /// Use their Trakt recommendations (history consent).
    pub trakt: bool,
    /// The `SearXNG` URL, when web search is on.
    pub searxng: Option<String>,
    /// `movie` or `tv` only.
    pub only: Option<&'static str>,
    /// Anime only.
    pub anime_only: bool,
    /// `library` or `new` (see [`super::Request::availability`]).
    pub availability: Option<&'static str>,
}

/// Library titles offered as candidates when only the library is wanted.
const LIBRARY_SAMPLE: i64 = 60;

/// Titles in the library (available or partly available) or, with
/// `wanted_too`, also requested or downloading.
///
/// # Errors
///
/// Fails on database errors, so a library filter never runs on a guess.
async fn library_keys(state: &AppState, wanted_too: bool) -> anyhow::Result<HashSet<Key>> {
    let statuses = if wanted_too { "2, 3, 4, 5" } else { "4, 5" };
    media_keys(
        state,
        &format!(r#""status" IN ({statuses}) OR "status4k" IN ({statuses})"#),
    )
    .await
}

/// Titles never worth a pick for this request: blocklisted ones, and
/// available or requested ones when the admin hides those. A library-only
/// request asked for the available ones.
///
/// As on the pages that list the picks, the copy that counts for `user_id`
/// is the first their requests go to, and requests for a labelled server's
/// copy hide nothing.
///
/// # Errors
///
/// Fails on database errors.
pub async fn hidden_keys(
    state: &AppState,
    settings: &Settings,
    user_id: i64,
    availability: Option<&str>,
) -> anyhow::Result<HashSet<Key>> {
    let on = |pointer: &str| crate::settings::public::truthy(settings.get(pointer));
    let mut hidden = String::from(r#""status" = 6"#);
    if on("/main/hideAvailable") && availability != Some("library") {
        let targets = state.db.user_record(user_id).await?;
        let targets = targets.and_then(|(user, _)| user.request_targets);
        for kind in requesttargets::MEDIA_TYPES {
            let there = match requesttargets::effective(settings, targets.as_deref(), kind).first()
            {
                Some(Slot::Service(id)) => format!(
                    r#""id" IN (SELECT s."mediaId" FROM "media_service_status" s WHERE s."serviceId" = {id} AND s."status" IN (4, 5))"#
                ),
                Some(Slot::Standard | Slot::Uhd) | None => {
                    String::from(r#"("status" IN (4, 5) OR "status4k" IN (4, 5))"#)
                }
            };
            write!(hidden, r#" OR ("mediaType" = '{kind}' AND {there})"#)?;
        }
    }
    if on("/main/hideRequested") {
        hidden.push_str(
            r#" OR "id" IN (SELECT r."mediaId" FROM "media_request" r WHERE r."status" IN (1, 2) AND r."isServiceRequest" = false)"#,
        );
    }
    media_keys(state, &hidden).await
}

/// The titles of the media rows this condition matches.
async fn media_keys(state: &AppState, filter: &str) -> anyhow::Result<HashSet<Key>> {
    Ok(state
        .db
        .rows(
            &format!(
                r#"SELECT "mediaType", CAST("tmdbId" AS BIGINT) AS "tmdbId" FROM "media" WHERE {filter}"#
            ),
            &[],
        )
        .await?
        .iter()
        .filter_map(|r| {
            let kind = match r.get("mediaType")?.as_str()? {
                "movie" => "movie",
                "tv" => "tv",
                _ => return None,
            };
            Some((kind, r.get("tmdbId")?.as_i64()?))
        })
        .collect())
}

/// A random sample of library titles of these kinds, as candidates.
async fn library_sample(
    state: &AppState,
    language: &str,
    library: &HashSet<Key>,
    kinds: &[&'static str],
    deadline: tokio::time::Instant,
) -> Vec<Candidate> {
    let mut keys: Vec<Key> = library
        .iter()
        .copied()
        .filter(|(kind, _)| kinds.contains(kind))
        .collect();
    // A different handful each time, so repeated requests don't repeat.
    let seed = crate::clock::now_millis();
    keys.sort_by_key(|(kind, id)| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&(kind, id, seed), &mut h);
        std::hash::Hasher::finish(&h)
    });
    keys.truncate(usize::try_from(LIBRARY_SAMPLE).unwrap_or(60));
    map_with_concurrency(keys, 8, |(kind, id): Key| async move {
        // Each lookup has its own deadline, so one slow title doesn't
        // throw away the ones already found.
        let details =
            tokio::time::timeout_at(deadline, state.tmdb.title_summary(kind, id, language))
                .await
                .ok()?
                .ok()?;
        candidate(&details, kind, "library")
    })
    .await
    .into_iter()
    .flatten()
    .collect()
}

/// The candidates and web snippets for a plan.
#[derive(Debug, Clone, Default)]
pub struct Gathered {
    /// Distinct candidates, best sources first.
    pub candidates: Vec<Candidate>,
    /// Web result lines.
    pub web: Vec<String>,
    /// With an availability filter: whether titles must be in `keys`
    /// (`true`) or not (`false`), so later additions follow it too.
    pub library: Option<(bool, HashSet<Key>)>,
}

impl Gathered {
    /// Whether this title passes the request's availability filter.
    #[must_use]
    pub fn allows(&self, key: &Key) -> bool {
        self.library
            .as_ref()
            .is_none_or(|(inside, keys)| keys.contains(key) == *inside)
    }
}

/// Who and what a lookup is for.
#[derive(Debug, Clone, Copy)]
pub struct Env<'a> {
    /// The app.
    pub state: &'a AppState,
    /// Current settings.
    pub settings: &'a Settings,
    /// The person.
    pub user_id: i64,
    /// TMDB's answer language.
    pub language: &'a str,
    /// TMDB's genres.
    pub genres: &'a Genres,
    /// The person's `showAdultContent`.
    pub show_adult: bool,
}

/// Look everything up at once, then merge: drop excluded and duplicate
/// titles and titles of the wrong kind, keep the first source per title.
///
/// # Errors
///
/// Fails when the library can't be read for an availability filter.
pub async fn gather<S: BuildHasher + Sync>(
    env: &Env<'_>,
    plan: &Plan,
    sources: &Sources,
    excluded: &HashSet<Key, S>,
) -> anyhow::Result<Gathered> {
    let Env {
        state,
        settings,
        user_id,
        language,
        genres,
        show_adult,
    } = *env;
    let anime = sources.anime_only || plan.anime;
    let kinds: Vec<&'static str> = match sources.only {
        Some(kind) => vec![kind],
        None if plan.media_types.is_empty() => vec!["movie", "tv"],
        None => {
            let mut k: Vec<&'static str> = plan.media_types.iter().map(|m| kind_of(m)).collect();
            k.dedup();
            k
        }
    };
    let deadline = tokio::time::Instant::now() + super::SEARCH_TIMEOUT;
    let keywords = tokio::time::timeout(Duration::from_secs(5), keyword_ids(state, &plan.keywords))
        .await
        .unwrap_or_default();

    let mut jobs: Vec<Job<'_, Vec<Candidate>>> = Vec::new();
    let ideas: Vec<Idea> = plan
        .title_ideas
        .iter()
        .take(super::prompts::MAX_IDEAS)
        .cloned()
        .collect();
    let idea_gate = std::sync::Arc::new(tokio::sync::Semaphore::new(6));
    for idea in ideas {
        let gate = std::sync::Arc::clone(&idea_gate);
        // Each outer deadline covers both the permit wait and lookup. A
        // slow idea cannot discard another idea's completed candidates.
        jobs.push(Box::pin(async move {
            let _permit = gate.acquire().await.ok();
            search_title(
                state,
                language,
                &idea.title,
                idea.year,
                kind_of(&idea.media_type),
                "idea",
                show_adult,
            )
            .await
            .into_iter()
            .collect()
        }));
    }
    if let Some(seed) = sources.seed {
        jobs.push(Box::pin(async move {
            let mut out = title_list(state, language, seed, "recommendations", 15, "similar").await;
            out.extend(title_list(state, language, seed, "similar", 10, "similar").await);
            out
        }));
    }
    for liked in sources.liked.iter().take(3).copied() {
        jobs.push(Box::pin(async move {
            title_list(state, language, liked, "recommendations", 6, "liked").await
        }));
    }
    if !plan.genres.is_empty() || !keywords.is_empty() || anime {
        for kind in &kinds {
            let q = DiscoverQuery {
                kind,
                genres: genres.ids(kind, &plan.genres),
                keywords: keywords.clone(),
                years: (plan.year_from, plan.year_to),
                anime,
                show_adult,
            };
            jobs.push(Box::pin(async move { discover(state, language, q).await }));
        }
    }
    if anime {
        jobs.push(Box::pin(async move {
            anilist(state, settings, language, plan, show_adult).await
        }));
    }
    if sources.trakt {
        jobs.push(Box::pin(async move {
            trakt(state, settings, user_id, language).await
        }));
    }
    let library = match sources.availability {
        Some("library") => {
            let keys = library_keys(state, false).await?;
            let wanted = kinds.clone();
            let sample_keys = keys.clone();
            jobs.push(Box::pin(async move {
                library_sample(state, language, &sample_keys, &wanted, deadline).await
            }));
            Some((true, keys))
        }
        Some(_) => Some((false, library_keys(state, true).await?)),
        None => None,
    };
    let queries = web_queries(plan, sources);
    let web_job = async {
        match &sources.searxng {
            Some(url) => web(&state.outbound, url, &queries).await,
            None => Vec::new(),
        }
    };
    let (found, web) = tokio::join!(
        collect_before(jobs, deadline),
        tokio::time::timeout_at(deadline, web_job),
    );
    let web = web.unwrap_or_default();

    let mut seen: HashSet<Key> = HashSet::new();
    let mut candidates = Vec::new();
    for c in found.into_iter().flatten() {
        if excluded.contains(&c.key()) || !kinds.contains(&c.media_type) {
            continue;
        }
        if c.adult && !show_adult {
            continue;
        }
        if sources.anime_only && !c.is_anime() {
            continue;
        }
        if let Some((inside, keys)) = &library {
            if keys.contains(&c.key()) != *inside {
                continue;
            }
        }
        if seen.insert(c.key()) {
            candidates.push(c);
        }
        if candidates.len() >= MAX_CANDIDATES {
            break;
        }
    }
    Ok(Gathered {
        candidates,
        web,
        library,
    })
}

async fn collect_before<T: Default + Send>(
    jobs: Vec<Job<'_, T>>,
    deadline: tokio::time::Instant,
) -> Vec<T> {
    let jobs: Vec<Job<'_, T>> = jobs
        .into_iter()
        .map(|job| {
            let job: Job<'_, T> = Box::pin(async move {
                tokio::time::timeout_at(deadline, job)
                    .await
                    .unwrap_or_default()
            });
            job
        })
        .collect();
    join_all(jobs).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn slow_source_does_not_discard_ready_candidates() {
        let jobs: Vec<Job<'_, Vec<i64>>> = vec![
            Box::pin(async { vec![42] }),
            Box::pin(std::future::pending()),
        ];
        let got = collect_before(
            jobs,
            tokio::time::Instant::now() + Duration::from_millis(20),
        )
        .await;
        assert_eq!(got, [vec![42], vec![]]);
    }

    #[tokio::test]
    async fn individual_ideas_keep_results_when_other_ideas_wait_or_time_out() {
        let gate = tokio::sync::Semaphore::new(1);
        let gate = &gate;
        let jobs: Vec<Job<'_, Vec<i64>>> = (0..8)
            .map(|index| {
                let job: Job<'_, Vec<i64>> = Box::pin(async move {
                    let _permit = gate.acquire().await.ok();
                    if index > 0 {
                        std::future::pending::<()>().await;
                    }
                    vec![index]
                });
                job
            })
            .collect();
        let got = collect_before(
            jobs,
            tokio::time::Instant::now() + Duration::from_millis(20),
        )
        .await;
        assert_eq!(got.first(), Some(&vec![0]));
        assert!(got.iter().skip(1).all(Vec::is_empty));
    }

    #[test]
    fn enabled_web_search_falls_back_and_normalizes_queries() {
        let mut plan = Plan {
            summary: String::from("Twisty psychological mysteries"),
            web_queries: vec![String::from("  ")],
            ..Plan::default()
        };
        let sources = Sources {
            searxng: Some(String::from("http://searxng:8080")),
            only: Some("tv"),
            ..Sources::default()
        };
        assert_eq!(
            web_queries(&plan, &sources),
            ["Twisty psychological mysteries TV series recommendations"]
        );
        assert!(web_queries(&plan, &Sources::default()).is_empty());
        assert_eq!(
            web_queries(&Plan::default(), &sources),
            ["TV series recommendations"]
        );
        plan.web_queries = [
            "  mystery recommendations ",
            "MYSTERY RECOMMENDATIONS",
            "slow burn shows",
            "ignored",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(
            web_queries(&plan, &sources),
            ["mystery recommendations", "slow burn shows"]
        );
    }

    #[tokio::test]
    async fn missing_model_queries_still_fetch_web_context() -> anyhow::Result<()> {
        crate::install_tls_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let app = axum::Router::new().route(
            "/search",
            axum::routing::get(
                move |axum::extract::Query(params): axum::extract::Query<
                    HashMap<String, String>,
                >| {
                    let tx = tx.clone();
                    async move {
                        drop(tx.send(params));
                        axum::Json(json!({"results": [{
                            "title": "Mystery recommendations",
                            "url": "https://example.test/mysteries",
                            "content": "Try a puzzle-box mystery."
                        }]}))
                    }
                },
            ),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let sources = Sources {
            searxng: Some(url.clone()),
            only: Some("tv"),
            ..Sources::default()
        };
        let plan = Plan {
            summary: String::from("Puzzle-box mysteries"),
            ..Plan::default()
        };
        let lines = web(&reqwest::Client::new(), &url, &web_queries(&plan, &sources)).await;
        server.abort();
        assert_eq!(lines.len(), 1, "search results reach ranking context");
        assert!(lines
            .first()
            .is_some_and(|s| s.contains("Try a puzzle-box mystery.")));
        let params = rx.try_recv()?;
        assert_eq!(
            params.get("q").map(String::as_str),
            Some("Puzzle-box mysteries TV series recommendations")
        );
        assert_eq!(params.get("format").map(String::as_str), Some("json"));
        Ok(())
    }

    #[test]
    fn candidate_from_details_and_search_results() {
        let details = json!({"id": 603, "title": "The Matrix", "release_date": "1999-03-30",
            "genres": [{"id": 28, "name": "Action"}], "vote_average": 8.2, "original_language": "en",
            "overview": "A hacker learns the truth.", "budget": 63_000_000});
        let c = candidate(&details, "movie", "idea");
        assert_eq!(c.as_ref().map(|c| c.year), Some(Some(1999)), "year");
        assert_eq!(
            c.as_ref().map(|c| c.genre_ids.clone()),
            Some(vec![28]),
            "genre ids from details"
        );
        assert_eq!(
            c.as_ref().map(Candidate::reference).as_deref(),
            Some("m603"),
            "reference"
        );
        assert!(
            c.as_ref().and_then(|c| c.tmdb.get("budget")).is_none(),
            "slimmed to card fields"
        );
        let anime =
            json!({"id": 1, "name": "Frieren", "genre_ids": [16, 18], "original_language": "ja"});
        assert!(
            candidate(&anime, "tv", "anilist").is_some_and(|c| c.is_anime()),
            "anime"
        );
        let adult = json!({"id": 2, "title": "x", "adult": true});
        assert!(
            candidate(&adult, "movie", "idea").is_some_and(|c| c.adult),
            "adult titles are flagged, for gather to drop unless shown"
        );
        assert!(
            candidate(&details, "movie", "idea").is_some_and(|c| !c.adult),
            "others are not"
        );
    }

    #[test]
    fn genre_ids_match_tv_merged_genres() {
        let mut g = Genres::default();
        g.tv.insert(String::from("action & adventure"), 10759);
        g.movie.insert(String::from("action"), 28);
        assert_eq!(
            g.ids("tv", &[String::from("Action")]),
            vec![10759],
            "tv merged genre"
        );
        assert_eq!(
            g.ids("movie", &[String::from("action")]),
            vec![28],
            "movie genre"
        );
    }

    #[tokio::test]
    async fn hides_what_the_server_hides() -> anyhow::Result<()> {
        let scratch = crate::dbtx::scratch::sqlite("ai-hidden").await?;
        let db = &scratch.db;
        db.execute(r#"INSERT INTO "user" ("id", "email", "permissions", "userType", "avatar") VALUES (1, 'hidden@example.test', 0, 1, '')"#, &[]).await?;
        db.execute(r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "status4k") VALUES (1, 'movie', 1, 6, 6), (2, 'movie', 2, 5, 1), (3, 'tv', 3, 1, 4), (4, 'movie', 4, 2, 1), (5, 'movie', 5, 1, 1)"#, &[]).await?;
        db.execute(r#"INSERT INTO "media_request" ("status", "type", "mediaId", "requestedById") VALUES (1, 'movie', 4, 1), (3, 'movie', 5, 1)"#, &[]).await?;
        let state = AppState::for_tests(db.clone(), &std::env::temp_dir())?;
        let on = json!({"hideAvailable": true, "hideRequested": true});
        for (main, availability, expected) in [
            (json!({}), None, vec![("movie", 1)]),
            (
                on.clone(),
                None,
                vec![("movie", 1), ("movie", 2), ("movie", 4), ("tv", 3)],
            ),
            (on, Some("library"), vec![("movie", 1), ("movie", 4)]),
        ] {
            let settings = Settings::from_file_value(json!({"main": main}), None)?;
            let mut hidden: Vec<Key> = hidden_keys(&state, &settings, 1, availability)
                .await?
                .into_iter()
                .collect();
            hidden.sort_unstable();
            assert_eq!(hidden, expected, "{availability:?}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn hides_by_the_copy_that_counts_for_the_user() -> anyhow::Result<()> {
        let scratch = crate::dbtx::scratch::sqlite("ai-hidden-copies").await?;
        let db = &scratch.db;
        // User 1 follows the default, user 2 asks for the dub of movies.
        db.execute(r#"INSERT INTO "user" ("id", "email", "permissions", "userType", "avatar", "requestTargets") VALUES (1, 'a@example.test', 0, 1, '', NULL), (2, 'b@example.test', 0, 1, '', '{"movie":[1],"tv":null}')"#, &[]).await?;
        db.execute(r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "status4k") VALUES (1, 'movie', 1, 5, 1), (2, 'movie', 2, 1, 1), (3, 'tv', 3, 5, 1), (4, 'movie', 4, 1, 1), (5, 'movie', 5, 6, 1)"#, &[]).await?;
        db.execute(r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status") VALUES (1, 1, 3), (2, 1, 5), (4, 2, 5)"#, &[]).await?;
        db.execute(r#"INSERT INTO "media_request" ("status", "type", "mediaId", "requestedById", "isServiceRequest", "serverId") VALUES (2, 'movie', 1, 2, true, 1)"#, &[]).await?;
        let state = AppState::for_tests(db.clone(), &std::env::temp_dir())?;
        let servers = json!([{"id": 0, "isDefault": true}, {"id": 1, "buttonLabel": "Dub"}, {"id": 2, "buttonLabel": "Kids"}]);
        for (user, available, requested, expected) in [
            (1, true, false, vec![("movie", 1), ("movie", 5), ("tv", 3)]),
            (2, true, false, vec![("movie", 2), ("movie", 5), ("tv", 3)]),
            (2, false, true, vec![("movie", 5)]),
        ] {
            let main = json!({"hideAvailable": available, "hideRequested": requested});
            let settings =
                Settings::from_file_value(json!({"main": main, "radarr": servers}), None)?;
            let mut hidden: Vec<Key> = hidden_keys(&state, &settings, user, None)
                .await?
                .into_iter()
                .collect();
            hidden.sort_unstable();
            assert_eq!(hidden, expected, "user {user}, {available}, {requested}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_wrong_year_still_finds_the_title() -> anyhow::Result<()> {
        let scratch = crate::dbtx::scratch::sqlite("ai-title-year").await?;
        let state = AppState::for_tests(scratch.db.clone(), &std::env::temp_dir())?;
        let remember = |query: &str, year: Option<&str>, results: Value| {
            let mut params = vec![
                ("query", query),
                ("page", "1"),
                ("include_adult", "false"),
                ("language", "en"),
            ];
            params.extend(year.map(|y| ("primary_release_year", y)));
            crate::tmdb::remember_for_tests("/search/movie", &params, json!({"results": results}));
        };
        let making_of = json!({"id": 955_101, "title": "Making of Wrong-Year Fixture", "release_date": "2017-01-01"});
        remember("Wrong Year Fixture", Some("2017"), json!([making_of]));
        remember(
            "Wrong Year Fixture",
            None,
            json!([
                {"id": 955_102, "title": "Wrong-Year Fixture", "release_date": "1977-01-01"},
                {"id": 955_103, "title": "Wrong-Year Fixture", "release_date": "2018-01-01"},
            ]),
        );
        remember("Year Fixture Lost", Some("2017"), json!([making_of]));
        remember("Year Fixture Lost", None, json!([]));
        let decades_away =
            json!({"id": 955_104, "title": "Year Fixture Seven", "release_date": "1979-01-01"});
        remember(
            "Year Fixture Seven",
            Some("2017"),
            json!([{"id": 955_105, "title": "Year Fixture Se7en", "release_date": "2017-01-01"}]),
        );
        remember("Year Fixture Seven", None, json!([decades_away]));
        remember("Year Fixture Old", Some("2017"), json!([]));
        remember(
            "Year Fixture Old",
            None,
            json!([
                making_of,
                {"id": 955_106, "title": "Year Fixture Old", "release_date": "1979-01-01"},
            ]),
        );
        for (title, expected) in [
            ("Wrong Year Fixture", 955_103),
            ("Year Fixture Lost", 955_101),
            ("Year Fixture Seven", 955_105),
            ("Year Fixture Old", 955_106),
        ] {
            let found = search_title(&state, "en", title, Some(2017), "movie", "idea", false).await;
            assert_eq!(found.map(|c| c.tmdb_id), Some(expected), "{title}");
        }
        assert!(!is_named(&making_of, "Wrong Year Fixture"));
        assert!(!is_named(&json!({"title": "?"}), "!"), "nothing to compare");
        Ok(())
    }

    #[test]
    fn accents_do_not_hide_a_title() {
        for (tmdb, model) in [
            ("Shōgun", "Shogun"),
            ("Pokémon", "POKEMON"),
            ("Amelie", "Amélie"),
        ] {
            assert!(is_named(&json!({"name": tmdb}), model), "{model}");
        }
        assert!(
            !is_named(&json!({"name": "パパ"}), "ハハ"),
            "other letters stay other letters"
        );
    }
}
