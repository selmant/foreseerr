//! AI recommendations, without a chat: a request (a mood, a title someone
//! loves, or nothing but their taste) goes through one run:
//!
//! 1. **plan**: the model reads the request, the person's taste card and
//!    feedback (and, only with their consent, their watch history) and
//!    says what to look for;
//! 2. **search**: Foreseerr finds real titles ([`retrieve`]);
//! 3. **rank**: the model picks from those, each with a one-line reason,
//!    and suggests follow-ups.
//!
//! Feedback (like, dislike, seen, not interested) is kept per title; once
//! enough is new, the model folds it into the person's taste card, which
//! they can read, edit or clear. Runs on the server connection count
//! toward the admin's daily limit.

pub mod auto;
pub mod prompts;
pub mod retrieve;
pub mod rows;
pub mod signals;
pub mod store;

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use self::prompts::{Context, Plan, Ranking, TasteUpdate};
use self::retrieve::{kind_of, Candidate, Genres, Key, Sources};
use self::store::{Origin, Reserve, Stage, Verdict};
use super::{AiError, Effective, ErrorKind, Policy, Prompt, Source, Unavailable};
use crate::auth::CurrentUser;
use crate::concurrency::map_with_concurrency;
use crate::db::Bind;
use crate::library::{Lib, Link};
use crate::mappinglayer::synccache::{is_anilist_watched_status, AnilistEntry};
use crate::mappinglayer::{watched, MediaType};
use crate::settings::Settings;
use crate::state::AppState;

const ADMIN: i64 = 2;
/// The longest request text accepted.
pub const MAX_PROMPT_CHARS: usize = 300;
/// The most refinements kept on one request.
const MAX_REFINEMENTS: usize = 6;
/// A run still working after this long is treated as stopped.
const STALE_AFTER_MINUTES: i64 = 10;
/// New feedback rows that trigger a taste card update.
const TASTE_AFTER_FEEDBACK: usize = 3;
/// The plan step gets this long before the run fails.
const PLAN_TIMEOUT: Duration = Duration::from_mins(3);
/// Looking up candidates gets this long; slow sources are dropped.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(45);
/// Each service gets this long to list watched titles.
const WATCHED_TIMEOUT: Duration = Duration::from_secs(10);
/// Each service gets this long to list the history sent with a request.
const HISTORY_TIMEOUT: Duration = Duration::from_secs(15);
/// The most history lines sent with a request.
const MAX_HISTORY_LINES: usize = 100;

/// What someone asked for.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// What they typed.
    pub prompt: String,
    /// "More like this" title.
    pub seed: Option<Key>,
    /// `movie` or `tv` only.
    pub only: Option<&'static str>,
    /// Anime only.
    pub anime: bool,
    /// Follow-ups tapped so far.
    pub refinements: Vec<String>,
    /// Started by a Discover row (not listed with their own requests).
    pub row: bool,
    /// `library`: only titles already in the library; `new`: only titles
    /// not in it yet (not available, requested or being downloaded).
    pub availability: Option<&'static str>,
}

impl Request {
    /// Read a request body.
    ///
    /// # Errors
    ///
    /// Fails on a too-long or malformed field.
    pub fn parse(body: &Map<String, Value>) -> Result<Self, AiError> {
        let prompt = body
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        if prompt.chars().count() > MAX_PROMPT_CHARS {
            return Err(AiError::input(format!(
                "Keep the request under {MAX_PROMPT_CHARS} characters."
            )));
        }
        let seed = match body.get("seed") {
            None | Some(Value::Null) => None,
            Some(Value::Object(seed)) => {
                let kind = seed.get("mediaType").and_then(Value::as_str);
                let id = seed.get("tmdbId").and_then(Value::as_i64);
                match (kind, id) {
                    (Some(kind @ ("movie" | "tv")), Some(id)) if id > 0 => {
                        Some((kind_of(kind), id))
                    }
                    _ => return Err(AiError::input("That title isn't valid.")),
                }
            }
            Some(_) => return Err(AiError::input("That title isn't valid.")),
        };
        let only = match body.get("only").and_then(Value::as_str) {
            Some("movie") => Some("movie"),
            Some("tv") => Some("tv"),
            Some(_) | None => None,
        };
        let refinements: Vec<String> = body
            .get("refinements")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|r| super::clip(r.trim(), 60))
                    .filter(|r| !r.is_empty())
                    .take(MAX_REFINEMENTS)
                    .collect()
            })
            .unwrap_or_default();
        let availability = match body.get("availability").and_then(Value::as_str) {
            Some("library") => Some("library"),
            Some("new") => Some("new"),
            Some(_) | None => None,
        };
        Ok(Self {
            prompt,
            seed,
            only,
            anime: body.get("anime").and_then(Value::as_bool).unwrap_or(false),
            refinements,
            row: false,
            availability,
        })
    }

    /// A stable identity for every recommendation constraint.
    #[must_use]
    pub fn cache_key(&self) -> String {
        let mut value = json!({"prompt": self.prompt, "seed": self.seed,
            "only": self.only, "anime": self.anime, "refinements": self.refinements});
        // Only when set, so rows saved before the filter keep their cache.
        if let (Some(a), Some(obj)) = (self.availability, value.as_object_mut()) {
            obj.insert(String::from("availability"), Value::from(a));
        }
        URL_SAFE_NO_PAD.encode(Sha256::digest(value.to_string().as_bytes()))
    }

    /// As stored with the run (the seed's title added for display).
    #[must_use]
    pub fn to_json(&self, seed_title: Option<&str>) -> Value {
        json!({
            "prompt": self.prompt,
            "seed": self.seed.map(|(kind, id)| json!({"mediaType": kind, "tmdbId": id, "title": seed_title.unwrap_or_default()})),
            "only": self.only,
            "anime": self.anime,
            "refinements": self.refinements,
            "availability": self.availability,
            "row": self.row,
            "rowKey": self.row.then(|| self.cache_key()),
        })
    }
}

/// The language TMDB answers in.
#[must_use]
pub fn language(settings: &Settings) -> String {
    settings
        .get("/main/locale")
        .and_then(Value::as_str)
        .filter(|l| !l.is_empty())
        .unwrap_or("en")
        .to_owned()
}

/// ISO timestamp for "now minus this many minutes" (or the start of
/// today in UTC with `None`), comparable with `Db::iso_sql` columns.
#[must_use]
pub fn iso_since(minutes_ago: Option<i64>) -> String {
    let now = chrono::Utc::now();
    minutes_ago.map_or_else(
        || now.format("%Y-%m-%dT00:00:00.000Z").to_string(),
        |m| {
            (now - chrono::Duration::minutes(m))
                .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string()
        },
    )
}

/// The start of this month in UTC (ISO), comparable with `Db::iso_sql` columns.
#[must_use]
pub fn month_start() -> String {
    chrono::Utc::now()
        .format("%Y-%m-01T00:00:00.000Z")
        .to_string()
}

/// The error for a user without a usable connection.
#[must_use]
pub fn unavailable_error(why: Unavailable) -> AiError {
    match why {
        Unavailable::Disabled => {
            AiError::not_eligible("AI features are turned off on this server.")
        }
        Unavailable::OwnNeedsSignIn => {
            AiError::reauth("Sign in to ChatGPT again in Profile → AI to keep using it.")
        }
        Unavailable::OwnMissing => AiError::new(
            ErrorKind::NotConfigured,
            "Your own AI account isn't connected. Connect it, or switch to the server connection, in Profile → AI.",
        ),
        Unavailable::NoServerConnection => AiError::new(
            ErrorKind::NotConfigured,
            "There's no AI connection you can use yet. Connect your own account in Profile → AI, or ask your admin.",
        ),
    }
}

/// The daily limit that applies to this user's runs on this connection
/// (None: no limit).
#[must_use]
pub const fn daily_limit(policy: &Policy, eff: &Effective, user: &CurrentUser) -> Option<u32> {
    if user.permissions & ADMIN != 0 || policy.daily_limit == 0 {
        return None;
    }
    match eff.source {
        Source::Own => None,
        Source::Server => Some(policy.daily_limit),
    }
}

/// Runs this user started on the server connection today, and the limit
/// that applies (None when unlimited).
///
/// # Errors
///
/// Fails on database errors.
pub async fn usage(
    state: &AppState,
    settings: &Settings,
    user: &CurrentUser,
) -> anyhow::Result<(Option<u32>, i64)> {
    let spent = store::server_runs_since(&state.db, user.id, &iso_since(None)).await?;
    let limit = super::effective(state, settings, user)
        .await?
        .ok()
        .and_then(|eff| daily_limit(&Policy::of(settings), &eff, user));
    Ok((limit, spent))
}

/// Start a run: check access and the daily limit, store it, and work on
/// it in the background. Returns the run id.
///
/// # Errors
///
/// Fails when the user has no usable connection, reached the limit, or
/// already has a run working.
pub async fn start(
    state: Arc<AppState>,
    settings: Arc<Settings>,
    user: CurrentUser,
    request: Request,
    origin: Origin,
) -> Result<i64, AiError> {
    let db_err = |e: anyhow::Error| AiError::internal(format!("{e:#}"));
    let eff = match super::effective(&state, &settings, &user)
        .await
        .map_err(db_err)?
    {
        Ok(eff) => eff,
        Err(why) => return Err(unavailable_error(why)),
    };
    if eff.model.is_none() {
        return Err(AiError::not_configured());
    }
    let policy = Policy::of(&settings);
    sweep_stale(&state).await;
    let seed_title = match request.seed {
        Some((kind, id)) => {
            let details = state
                .tmdb
                .title_summary(kind, id, &language(&settings))
                .await
                .map_err(|_| AiError::input("That title couldn't be found on TMDB."))?;
            retrieve::candidate(&details, kind, "seed").map(|c| c.title)
        }
        None => None,
    };
    let source = match eff.source {
        Source::Own => "own",
        Source::Server => "server",
    };
    let (run_id, created) = store::reserve_run(
        &state.db,
        user.id,
        &request,
        seed_title.as_deref(),
        Reserve {
            source,
            model: eff.model.as_deref(),
            daily_limit: daily_limit(&policy, &eff, &user),
            monthly_tokens: (policy.monthly_token_budget > 0)
                .then_some(policy.monthly_token_budget),
            origin,
            // The nightly job refreshes rows that would go stale during the day.
            fresh_minutes: if origin == Origin::Scheduled {
                (policy.row_refresh_days * 24 * 60 - auto::REFRESH_AHEAD_MINUTES).max(60)
            } else {
                policy.row_refresh_days * 24 * 60
            },
        },
    )
    .await?;
    if !created {
        return Ok(run_id);
    }
    tokio::spawn(async move {
        let (result, tokens) = super::counting(Box::pin(async {
            tokio::time::timeout(
                Duration::from_mins(9),
                work(&state, &settings, &user, &eff, run_id, &request),
            )
            .await
            .unwrap_or_else(|_| Err(AiError::network("This request took too long. Try again.")))
        }))
        .await;
        if let Err(e) = store::add_tokens(&state.db, run_id, tokens).await {
            tracing::warn!("recording AI run {run_id} tokens failed: {e:#}");
        }
        let saved = match &result {
            Ok(done) => store::finish(&state.db, run_id, done).await,
            Err(e) => {
                tracing::info!("AI run {run_id} for user {} failed: {}", user.id, e.message);
                store::fail(&state.db, run_id, &e.to_json()).await
            }
        };
        if let Err(e) = saved {
            tracing::warn!("saving AI run {run_id} failed: {e:#}");
        }
        if result.is_ok()
            && matches!(store::run(&state.db, user.id, run_id).await, Ok(Some(r)) if r.stage == "done")
        {
            let (updated, tokens) = super::counting(maybe_update_taste(&state, &eff, &user)).await;
            if let Err(e) = updated {
                tracing::info!(
                    "updating the taste card of user {} failed: {}",
                    user.id,
                    e.message
                );
            }
            if let Err(e) = store::add_tokens(&state.db, run_id, tokens).await {
                tracing::warn!("recording taste card tokens failed: {e:#}");
            }
        }
    });
    Ok(run_id)
}

/// The person's taste, feedback and (with consent) history, plus the
/// titles never to suggest.
struct Person {
    ctx: Context,
    /// Lines in `ctx.liked` / `ctx.avoid` that come from watch history,
    /// dropped if consent is withdrawn while the request works.
    history_lines: HashSet<String>,
    liked: Vec<Key>,
    excluded: HashSet<Key>,
    trakt: bool,
}

async fn person(
    state: &AppState,
    settings: &Settings,
    user_id: i64,
    request: &Request,
    seed_line: Option<String>,
) -> anyhow::Result<Person> {
    let prefs = super::store::prefs(&state.db, user_id).await?;
    let policy = Policy::of(settings);
    let taste = store::taste(&state.db, user_id)
        .await?
        .map(|(card, _)| card);
    let feedback = store::feedback(&state.db, user_id, 200).await?;
    let mut liked_lines = Vec::new();
    let mut avoid_lines = Vec::new();
    let mut liked = Vec::new();
    let mut excluded = store::feedback_keys(&state.db, user_id).await?;
    for f in &feedback {
        let key = (kind_of(&f.media_type), f.tmdb_id);
        let label = if f.title.is_empty() {
            format!("{} #{}", f.media_type, f.tmdb_id)
        } else {
            f.title.clone()
        };
        let Some(verdict) = Verdict::parse(&f.kind) else {
            continue;
        };
        excluded.insert(key);
        if verdict == Verdict::Like {
            liked.push(key);
            if liked_lines.len() < 25 {
                liked_lines.push(label);
            }
        } else if avoid_lines.len() < 40 {
            avoid_lines.push(format!("{label} ({})", verdict.describe()));
        }
    }
    if let Some(seed) = request.seed {
        excluded.insert(seed);
    }
    // Hiding what they already watched happens here, on this server; it
    // sends nothing to the model.
    let watched = watched::load_within(state, settings, user_id, WATCHED_TIMEOUT).await;
    for (kind, ids) in [("movie", &watched.movie), ("tv", &watched.tv)] {
        for id in ids {
            if let Some(id) = whole(*id) {
                excluded.insert((kind, id));
            }
        }
    }
    for row in state.db.rows(r#"SELECT "simklType", "animeType", CAST("tmdbId" AS BIGINT) AS "tmdbId" FROM "simkl_sync_item" WHERE "userId" = ?1 AND "lastWatchedAt" IS NOT NULL AND "tmdbId" IS NOT NULL"#, &[Bind::Int(user_id)]).await? {
        if let Some(id) = row.get("tmdbId").and_then(Value::as_i64) {
            let kind = if row.get("simklType").and_then(Value::as_str) == Some("movie") || row.get("simklType").and_then(Value::as_str) == Some("anime") && row.get("animeType").and_then(Value::as_str) == Some("movie") { "movie" } else { "tv" };
            excluded.insert((kind, id));
        }
    }
    // What they did with earlier picks: requested them always counts,
    // watching or rating them only with consent to use their history.
    if let Err(e) = signals::sync(state, settings, user_id, Some(&watched), false).await {
        tracing::info!("finding what user {user_id} did with their picks failed: {e:#}");
    }
    for row in state.db.rows(r#"SELECT "mediaType", CAST("tmdbId" AS BIGINT) AS "tmdbId" FROM "ai_signal" WHERE "userId" = ?1 AND "kind" = 'requested'"#, &[Bind::Int(user_id)]).await? {
        if let (Some(kind), Some(id)) = (
            row.get("mediaType").and_then(Value::as_str),
            row.get("tmdbId").and_then(Value::as_i64),
        ) {
            excluded.insert((kind_of(kind), id));
        }
    }
    let mut history_lines = HashSet::new();
    for signal in signals::recent(&state.db, user_id, prefs.use_history, 40).await? {
        let from_history = signal.is_history();
        let line = match signal.line() {
            Some((true, line)) if liked_lines.len() < 35 => {
                liked_lines.push(line.clone());
                line
            }
            Some((false, line)) if avoid_lines.len() < 50 => {
                avoid_lines.push(line.clone());
                line
            }
            Some(_) | None => continue,
        };
        if from_history {
            history_lines.insert(line);
        }
    }
    let history = if prefs.use_history {
        history(state, settings, user_id).await
    } else {
        Vec::new()
    };
    Ok(Person {
        ctx: Context {
            request: request.prompt.clone(),
            seed: seed_line,
            only: request.only,
            anime_only: request.anime,
            refinements: request.refinements.clone(),
            taste,
            liked: liked_lines,
            avoid: avoid_lines,
            history,
            web_search_enabled: policy.searxng_enabled && !policy.searxng_url.is_empty(),
        },
        history_lines,
        liked,
        excluded,
        trakt: prefs.use_history,
    })
}

/// A float id as an integer, when it is one.
fn whole(id: f64) -> Option<i64> {
    let text = format!("{id:.0}");
    text.parse::<i64>().ok().filter(|n| *n > 0)
}

fn title_year(item: Option<&Value>) -> Option<String> {
    let item = item?;
    let title = item.get("title").and_then(Value::as_str)?;
    Some(
        item.get("year")
            .and_then(Value::as_i64)
            .map_or_else(|| title.to_owned(), |y| format!("{title} ({y})")),
    )
}

/// Their best rated and last watched titles on Trakt.
async fn trakt_history(state: &AppState, settings: &Settings, user_id: i64) -> Vec<String> {
    let mut lines = Vec::new();
    let Ok(client) = crate::mediaactions::trakt::user_client(state, settings, user_id).await else {
        return lines;
    };
    let Ok(snap) = crate::mappinglayer::synccache::warm_trakt(&client, user_id).await else {
        return lines;
    };
    for (items, key) in [
        (&snap.ratings_movies, "movie"),
        (&snap.ratings_shows, "show"),
    ] {
        let mut rated: Vec<(i64, String)> = items
            .iter()
            .filter_map(|r| {
                let rating = r.get("rating").and_then(Value::as_i64)?;
                Some((rating, title_year(r.get(key))?))
            })
            .collect();
        rated.sort_by_key(|(rating, _)| std::cmp::Reverse(*rating));
        lines.extend(
            rated
                .into_iter()
                .take(12)
                .map(|(rating, t)| format!("{t}: rated {rating}/10")),
        );
    }
    for (items, key) in [
        (&snap.watched_movies, "movie"),
        (&snap.watched_shows, "show"),
    ] {
        let mut watched: Vec<(String, String)> = items
            .iter()
            .filter_map(|w| {
                let when = w
                    .get("last_watched_at")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                Some((when, title_year(w.get(key))?))
            })
            .collect();
        watched.sort_by(|a, b| b.0.cmp(&a.0));
        lines.extend(
            watched
                .into_iter()
                .take(10)
                .map(|(_, t)| format!("{t}: watched")),
        );
    }
    lines
}

/// The movies and series they last watched on Jellyfin.
async fn jellyfin_history(state: &AppState, settings: &Settings, user_id: i64) -> Vec<String> {
    let lib = Lib {
        state,
        settings,
        user_id,
    };
    let Ok(Link::Linked(linked)) = lib.link().await else {
        return Vec::new();
    };
    let client = &linked.client;
    // A series only counts as played once every episode is, so the ones
    // they are watching come from the episodes.
    let played = |kind: &str, limit: usize| {
        [
            ("userId", client.user_id().to_owned()),
            ("Recursive", String::from("true")),
            ("IncludeItemTypes", kind.to_owned()),
            ("Filters", String::from("IsPlayed")),
            ("SortBy", String::from("DatePlayed")),
            ("SortOrder", String::from("Descending")),
            ("Limit", limit.to_string()),
        ]
    };
    let (movie_params, episode_params) = (played("Movie", 10), played("Episode", 100));
    let (movies, episodes) =
        tokio::join!(client.browse(&movie_params), client.browse(&episode_params));
    let mut lines: Vec<String> = movies
        .map(|(items, _)| items)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let year = item
                .num("ProductionYear")
                .map(|y| format!(" ({y:.0})"))
                .unwrap_or_default();
            Some(format!("{}{year}: watched", item.str("Name")?))
        })
        .collect();
    let mut series: Vec<String> = Vec::new();
    for item in episodes.map(|(items, _)| items).unwrap_or_default() {
        let Some(line) = item.str("SeriesName").map(|s| format!("{s}: watched")) else {
            continue;
        };
        if series.len() < 10 && !series.contains(&line) {
            series.push(line);
        }
    }
    lines.append(&mut series);
    lines
}

/// Their best rated (then other watched) titles on `AniList`. Its list is
/// kept as TMDB ids, so the names come from TMDB.
async fn anilist_history(state: &AppState, settings: &Settings, user_id: i64) -> Vec<String> {
    let Some(list) = watched::anilist_list(state, settings, user_id).await else {
        return Vec::new();
    };
    let mut entries: Vec<_> = list
        .entries
        .iter()
        .filter(|e| e.rating.is_some() || is_anilist_watched_status(e.status.as_deref()))
        .collect();
    entries.sort_by(|a, b| {
        let rating = |e: &AnilistEntry| e.rating.unwrap_or_default();
        rating(b).total_cmp(&rating(a))
    });
    // Seasons listed apart on AniList are one title on TMDB.
    let mut seen = HashSet::new();
    let titles: Vec<(Key, Option<f64>)> = entries
        .into_iter()
        .map(|e| {
            let kind = match e.media_type {
                MediaType::Movie => "movie",
                MediaType::Tv => "tv",
            };
            ((kind, e.tmdb_id), e.rating)
        })
        .filter(|(key, _)| seen.insert(*key))
        .take(15)
        .collect();
    let lang = language(settings);
    let lang = lang.as_str();
    map_with_concurrency(titles, 5, |((kind, id), rating)| async move {
        let details = state.tmdb.title_summary(kind, id, lang).await.ok()?;
        let title = retrieve::candidate(&details, kind, "history")?;
        let year = title.year.map(|y| format!(" ({y})")).unwrap_or_default();
        let what = rating.map_or_else(|| String::from("watched"), |r| format!("rated {r}/10"));
        Some(format!("{}{year}: {what}", title.title))
    })
    .await
    .into_iter()
    .flatten()
    .collect()
}

/// One history source: nothing from it when it's too slow.
async fn or_nothing(source: impl Future<Output = Vec<String>> + Send) -> Vec<String> {
    tokio::time::timeout(HISTORY_TIMEOUT, source)
        .await
        .unwrap_or_default()
}

/// Recent and top-rated titles from Trakt, Jellyfin, `AniList`, Simkl and
/// the Foreseerr watchlist, as short lines. Only called with the person's
/// consent.
async fn history(state: &AppState, settings: &Settings, user_id: i64) -> Vec<String> {
    let services: [Vec<String>; 3] = tokio::join!(
        or_nothing(Box::pin(trakt_history(state, settings, user_id))),
        or_nothing(Box::pin(jellyfin_history(state, settings, user_id))),
        or_nothing(Box::pin(anilist_history(state, settings, user_id))),
    )
    .into();
    let mut lines = services.concat();
    let simkl = state
        .db
        .rows(
            r#"SELECT "title", "year", "userRating", "status" FROM "simkl_sync_item" WHERE "userId" = ?1 AND "lastWatchedAt" IS NOT NULL ORDER BY "lastWatchedAt" DESC LIMIT 15"#,
            &[Bind::Int(user_id)],
        )
        .await
        .unwrap_or_default();
    for row in simkl {
        let Some(title) = row.get("title").and_then(Value::as_str) else {
            continue;
        };
        let year = row
            .get("year")
            .and_then(Value::as_i64)
            .map(|y| format!(" ({y})"))
            .unwrap_or_default();
        let rating = row
            .get("userRating")
            .and_then(Value::as_f64)
            .map(|r| format!(", rated {r:.0}/10"))
            .unwrap_or_default();
        lines.push(format!("{title}{year}: watched{rating}"));
    }
    if let Ok((rows, _)) = state.db.watchlist_page(user_id, 15, 0).await {
        lines.extend(
            rows.into_iter()
                .map(|r| format!("{}: on their watchlist", r.title)),
        );
    }
    // Two services often list the same title.
    let mut seen = HashSet::new();
    lines.retain(|line| seen.insert(line.clone()));
    lines.truncate(MAX_HISTORY_LINES);
    lines
}

async fn current_access(
    state: &AppState,
    eff: &Effective,
    user: &CurrentUser,
) -> Result<Effective, AiError> {
    let err = |e: anyhow::Error| AiError::internal(format!("{e:#}"));
    let settings = state.settings.current().await.map_err(err)?;
    let mut user = user.clone();
    user.permissions = state
        .db
        .user(user.id)
        .await
        .map_err(err)?
        .ok_or_else(AiError::not_configured)?
        .permissions;
    let current = super::effective(state, &settings, &user)
        .await
        .map_err(err)?
        .map_err(unavailable_error)?;
    if current.connection.id != eff.connection.id
        || current.connection.session_version != eff.connection.session_version
        || current.source != eff.source
        || current.model != eff.model
    {
        return Err(AiError::input(
            "Your AI connection changed while this request was working. Try again.",
        ));
    }
    Ok(current)
}

async fn ask<T: for<'de> serde::Deserialize<'de>>(
    state: &AppState,
    eff: &Effective,
    user: &CurrentUser,
    run_id: Option<i64>,
    instructions: &str,
    input: &str,
    schema: (&str, &Value),
) -> Result<T, AiError> {
    if let Some(id) = run_id {
        let run = store::run(&state.db, user.id, id)
            .await
            .map_err(|e| AiError::internal(format!("{e:#}")))?;
        if !run.is_some_and(|r| matches!(r.stage.as_str(), "planning" | "searching" | "ranking")) {
            return Err(AiError::input("This recommendation request has stopped."));
        }
    }
    // Check current policy here; complete also validates the connection
    // under its dispatch gate, which orders removal against every attempt.
    let current = current_access(state, eff, user).await?;
    let answer = super::complete(
        state,
        &current.connection,
        current.model.as_deref(),
        &Prompt {
            instructions,
            input,
            schema: Some(schema),
        },
    )
    .await?;
    prompts::parse_json(&answer).map_err(|e| {
        tracing::info!("the model's answer wasn't the JSON asked for: {e}");
        AiError::upstream("The model's answer couldn't be read. Try again, or pick another model.")
    })
}

async fn work(
    state: &AppState,
    settings: &Settings,
    user: &CurrentUser,
    eff: &Effective,
    run_id: i64,
    request: &Request,
) -> Result<Value, AiError> {
    let db_err = |e: anyhow::Error| AiError::internal(format!("{e:#}"));
    let lang = language(settings);
    let policy = Policy::of(settings);
    let seed = match request.seed {
        Some((kind, id)) => state
            .tmdb
            .title_summary(kind, id, &lang)
            .await
            .ok()
            .and_then(|d| retrieve::candidate(&d, kind, "seed")),
        None => None,
    };
    let genres = Genres::load(state).await;
    let seed_line = seed.as_ref().map(|s| {
        let line = s.line(&genres);
        let year = line.year.map(|y| format!(" ({y})")).unwrap_or_default();
        format!(
            "{}{year} [{}] — {}: {}",
            line.title,
            s.media_type,
            line.genres.join(", "),
            line.overview
        )
    });
    let mut person = person(state, settings, user.id, request, seed_line)
        .await
        .map_err(db_err)?;
    person.excluded.extend(
        retrieve::hidden_keys(state, settings, user.id, request.availability)
            .await
            .map_err(db_err)?,
    );

    let plan_schema = prompts::plan_schema();
    let plan: Plan = tokio::time::timeout(
        PLAN_TIMEOUT,
        ask(
            state,
            eff,
            user,
            Some(run_id),
            prompts::PLAN_INSTRUCTIONS,
            &prompts::plan_input(&person.ctx, &genres.all_names()),
            ("recommendation_plan", &plan_schema),
        ),
    )
    .await
    .map_err(|_| {
        AiError::network("The model took too long to answer. Try again, or pick a faster model.")
    })??;

    current_access(state, eff, user).await?;
    store::set_stage(&state.db, run_id, Stage::Searching)
        .await
        .map_err(db_err)?;
    let sources = Sources {
        seed: request.seed,
        liked: person.liked.clone(),
        trakt: person.trakt,
        searxng: (policy.searxng_enabled && !policy.searxng_url.is_empty())
            .then(|| policy.searxng_url.clone()),
        only: request.only,
        anime_only: request.anime,
        availability: request.availability,
    };
    let gathered = retrieve::gather(
        &retrieve::Env {
            state,
            settings,
            user_id: user.id,
            language: &lang,
            genres: &genres,
            show_adult: user.show_adult,
        },
        &plan,
        &sources,
        &person.excluded,
    )
    .await
    .map_err(|e| AiError::internal(format!("looking up the library failed: {e:#}")))?;
    if gathered.candidates.is_empty() {
        return Err(AiError::input(
            "Nothing matching turned up. Try wording it differently or widening it.",
        ));
    }

    store::set_stage(&state.db, run_id, Stage::Ranking)
        .await
        .map_err(db_err)?;
    let lines: Vec<_> = gathered
        .candidates
        .iter()
        .map(|c| c.line(&genres))
        .collect();
    let rank_schema = prompts::rank_schema();
    if !super::store::prefs(&state.db, user.id)
        .await
        .map_err(db_err)?
        .use_history
    {
        // Consent was withdrawn while this request worked: nothing from
        // their history goes out, explicit feedback still does.
        person.ctx.history.clear();
        let from_history = &person.history_lines;
        person.ctx.liked.retain(|l| !from_history.contains(l));
        person.ctx.avoid.retain(|l| !from_history.contains(l));
    }
    let ranking: Ranking = ask(
        state,
        eff,
        user,
        Some(run_id),
        prompts::RANK_INSTRUCTIONS,
        &prompts::rank_input(&person.ctx, &lines, &gathered.web),
        ("recommendation_picks", &rank_schema),
    )
    .await?;

    let mut picked: Vec<(Candidate, String)> = Vec::new();
    let mut taken: HashSet<Key> = HashSet::new();
    for pick in ranking.picks.iter().take(prompts::MAX_PICKS) {
        let reference = pick.reference.trim().trim_matches(|c| c == '[' || c == ']');
        if let Some(c) = gathered
            .candidates
            .iter()
            .find(|c| c.reference() == reference)
        {
            if taken.insert(c.key()) {
                picked.push((c.clone(), clip_why(&pick.why)));
            }
        }
    }
    for extra in ranking.extra.iter().take(prompts::MAX_EXTRA) {
        let kind = kind_of(&extra.media_type);
        if request.only.is_some_and(|only| only != kind) {
            continue;
        }
        if let Some(c) = retrieve::search_title(
            state,
            &lang,
            &extra.title,
            extra.year,
            kind,
            "idea",
            user.show_adult,
        )
        .await
        {
            // The reason is about the title the model named; a loose match
            // or a namesake from another time would show it on another one.
            if retrieve::is_named(&c.tmdb, &extra.title)
                && retrieve::is_near(extra.year, c.year)
                && (!request.anime || c.is_anime())
                && (user.show_adult || !c.adult)
                && !person.excluded.contains(&c.key())
                && gathered.allows(&c.key())
                && taken.insert(c.key())
            {
                picked.push((c, clip_why(&extra.why)));
            }
        }
    }
    if picked.is_empty() {
        return Err(AiError::upstream(
            "The model didn't pick any of the titles found. Try again.",
        ));
    }
    let refinements: Vec<String> = ranking
        .refinements
        .iter()
        .map(|r| super::clip(r.trim(), 40))
        .filter(|r| !r.is_empty())
        .take(5)
        .collect();
    Ok(json!({
        "headline": super::clip(ranking.headline.trim(), 80),
        "summary": super::clip(plan.summary.trim(), 160),
        "picks": picked.iter().map(|(c, why)| json!({
            "mediaType": c.media_type,
            "tmdbId": c.tmdb_id,
            "why": why,
            "source": c.source,
            "tmdb": c.tmdb,
        })).collect::<Vec<_>>(),
        "refinements": refinements,
        "candidates": gathered.candidates.len(),
        "usedWeb": !gathered.web.is_empty(),
    }))
}

fn clip_why(why: &str) -> String {
    super::clip(why.trim(), 200)
}

/// Fold new feedback into the taste card when enough has piled up.
async fn maybe_update_taste(
    state: &AppState,
    eff: &Effective,
    user: &CurrentUser,
) -> Result<(), AiError> {
    let user_id = user.id;
    let db_err = |e: anyhow::Error| AiError::internal(format!("{e:#}"));
    let (current, version) = store::taste_snapshot(&state.db, user_id)
        .await
        .map_err(db_err)?;
    let new = store::pending_batch(&state.db, user_id)
        .await
        .map_err(db_err)?;
    // Only requests: watches and ratings would stay in the card after
    // consent to use history is withdrawn, so they reach the model only
    // per request, while consent lasts.
    let actions = signals::unlearned(&state.db, user_id, false)
        .await
        .map_err(db_err)?;
    if new.len() + actions.len() < TASTE_AFTER_FEEDBACK {
        return Ok(());
    }
    let mut lines: Vec<String> = new
        .iter()
        .map(|f| {
            let verdict = Verdict::parse(&f.kind).map_or("not interested", Verdict::describe);
            format!("{} ({}): {verdict}", f.title, f.media_type)
        })
        .collect();
    lines.extend(actions.iter().filter_map(|a| {
        a.line()
            .map(|(liked, line)| format!("{line}: {}", if liked { "liked" } else { "disliked" }))
    }));
    let requests: Vec<String> = store::personal_runs(&state.db, user_id, 8)
        .await
        .map_err(db_err)?
        .iter()
        .filter_map(|r| r.request.get("prompt").and_then(Value::as_str))
        .filter(|p| !p.trim().is_empty())
        .map(|p| super::clip(p.trim(), 120))
        .collect();
    let schema = prompts::taste_schema();
    let update: TasteUpdate = ask(
        state,
        eff,
        user,
        None,
        prompts::TASTE_INSTRUCTIONS,
        &prompts::taste_input(Some(current.as_str()), &lines, &requests),
        ("taste_card", &schema),
    )
    .await?;
    let card = super::clip(update.card.trim(), prompts::TASTE_MAX_CHARS);
    if card.is_empty() {
        return Ok(());
    }
    let applied = store::apply_taste(&state.db, user_id, version, &card, &new)
        .await
        .map_err(db_err)?;
    if applied {
        let ids: Vec<i64> = actions.iter().map(|a| a.id).collect();
        signals::mark_learned(&state.db, user_id, &ids)
            .await
            .map_err(db_err)?;
    }
    Ok(())
}

/// Fail runs a restart left working.
pub async fn sweep_stale(state: &AppState) {
    match store::fail_stale_runs(&state.db, &iso_since(Some(STALE_AFTER_MINUTES))).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("marked {n} unfinished AI runs as failed"),
        Err(e) => tracing::warn!("sweeping unfinished AI runs failed: {e:#}"),
    }
}

/// How much new feedback waits to be folded into the taste card.
///
/// # Errors
///
/// Fails on database errors.
pub async fn pending_feedback(state: &AppState, user_id: i64) -> anyhow::Result<(usize, usize)> {
    store::feedback_counts(&state.db, user_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_requests() {
        let body = json!({"prompt": "  cozy mystery  ", "seed": {"mediaType": "tv", "tmdbId": 1399}, "only": "tv", "refinements": ["Less violent", ""]});
        let parsed = body.as_object().map(Request::parse).and_then(Result::ok);
        assert!(parsed.is_some(), "request parses");
        let req = parsed.unwrap_or_default();
        assert_eq!(req.prompt, "cozy mystery", "trimmed");
        assert_eq!(req.seed, Some(("tv", 1399)), "seed");
        assert_eq!(req.only, Some("tv"), "only");
        assert_eq!(
            req.refinements,
            vec![String::from("Less violent")],
            "blank refinements dropped"
        );
        let long = json!({"prompt": "x".repeat(MAX_PROMPT_CHARS + 1)});
        assert!(
            long.as_object()
                .map(Request::parse)
                .is_some_and(|r| r.is_err()),
            "too long"
        );
        let bad = json!({"seed": {"mediaType": "game", "tmdbId": 1}});
        assert!(
            bad.as_object()
                .map(Request::parse)
                .is_some_and(|r| r.is_err()),
            "bad seed"
        );
    }

    #[test]
    fn whole_ids() {
        assert_eq!(whole(603.0), Some(603), "integral float");
        assert_eq!(whole(-1.0), None, "negative");
    }
}

#[cfg(test)]
mod worker_review_tests {
    use super::*;
    use crate::ai::store::{Kind, Owner, Status, Write};
    use crate::dbtx::scratch;

    #[tokio::test]
    async fn worker_passes_fallback_web_results_to_ranking_and_stops_after_disconnect(
    ) -> anyhow::Result<()> {
        let scratch = scratch::sqlite("worker-web-handoff").await?;
        scratch.db.execute(r#"INSERT INTO "user" ("id", "email", "permissions", "userType", "avatar") VALUES (1, 'worker@example.test', 0, 1, '')"#, &[]).await?;
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-ai-worker-{}",
            crate::standalone::settingsfile::uuid_v4()?
        ));
        std::fs::create_dir_all(&dir)?;
        let state = AppState::for_tests(scratch.db.clone(), &dir)?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let app = axum::Router::new()
            .route("/search", axum::routing::get(|| async { axum::Json(json!({"results": [{"title":"Test search", "url":"https://example.test/", "content":"WEB_HANDOFF_SENTINEL"}]})) }))
            .route("/chat/completions", axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                let tx = tx.clone();
                async move {
                    let schema = body.pointer("/response_format/json_schema/name").and_then(Value::as_str);
                    let answer = if schema == Some("recommendation_plan") {
                        json!({"summary":"Worker mystery test", "mediaTypes":["movie"], "anime":false,
                            "titleIdeas":[{"title":"PR55 Worker Fixture", "year":2026, "mediaType":"movie"}],
                            "genres":[], "keywords":[], "yearFrom":null, "yearTo":null, "webQueries":[]})
                    } else {
                        drop(tx.send(body.clone()));
                        json!({"headline":"Test", "picks":[{"ref":"m955001", "why":"A matching mystery"}], "extra":[], "refinements":[]})
                    };
                    axum::Json(json!({"choices":[{"message":{"content":answer.to_string()}}]}))
                }
            }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        state
            .settings
            .update(|doc| {
                doc["ai"] = json!({"enabled":true, "searxng":{"enabled":true,"url":url}});
            })
            .await?;
        let vault = super::super::vault(&state).map_err(|e| anyhow::anyhow!("{e}"))?;
        let held = super::super::store::lock().await;
        super::super::store::save(
            &state.db,
            &vault,
            Owner::Server,
            Write {
                kind: Kind::OpenAi,
                base_url: Some(url),
                model: Some(String::from("test")),
                credentials: None,
                identity: None,
                status: Status::Ok,
            },
            &held,
        )
        .await?;
        drop(held);
        let settings = state.settings.current().await?;
        let user = CurrentUser {
            id: 1,
            permissions: 0,
            webpush_enabled: false,
            locale: None,
            show_adult: false,
        };
        let eff = super::super::effective(&state, &settings, &user)
            .await?
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        for kind in ["movie", "tv"] {
            crate::tmdb::remember_for_tests(
                &format!("/genre/{kind}/list"),
                &[("language", "en")],
                json!({"genres":[]}),
            );
        }
        crate::tmdb::remember_for_tests(
            "/search/movie",
            &[
                ("query", "PR55 Worker Fixture"),
                ("page", "1"),
                ("include_adult", "false"),
                ("language", "en"),
                ("primary_release_year", "2026"),
            ],
            json!({"results":[{"id":955_001,"title":"PR55 Worker Fixture","release_date":"2026-01-01","original_language":"en","genre_ids":[]}]}),
        );
        let request = Request {
            prompt: String::from("Mystery"),
            only: Some("movie"),
            ..Request::default()
        };
        let id =
            store::create_run(&state.db, 1, &request.to_json(None), "server", Some("test")).await?;
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            work(&state, &settings, &user, &eff, id, &request),
        )
        .await?;
        let result = result.map_err(|e| anyhow::anyhow!("{e}"))?;
        assert_eq!(result.get("usedWeb"), Some(&Value::Bool(true)));
        let ranking = rx.try_recv()?;
        assert!(
            ranking.to_string().contains("WEB_HANDOFF_SENTINEL"),
            "fallback web result reaches the actual ranking model request"
        );
        super::super::store::delete(&state.db, Owner::Server).await?;
        let schema = prompts::taste_schema();
        let stopped = ask::<TasteUpdate>(
            &state,
            &eff,
            &user,
            None,
            "test",
            "private",
            ("taste_card", &schema),
        )
        .await;
        assert!(
            stopped.is_err(),
            "removed endpoint cannot receive a subsequent model call"
        );
        assert!(rx.try_recv().is_err());
        server.abort();
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn simkl_watches_are_excluded_without_history_consent() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("simkl-exclusion").await?;
        scratch.db.execute(r#"INSERT INTO "user" ("id", "email", "permissions", "userType", "avatar") VALUES (1, 'simkl@example.test', 0, 1, '')"#, &[]).await?;
        for (kind, anime, id) in [
            ("movie", None, 101),
            ("show", None, 102),
            ("anime", Some("movie"), 103),
            ("anime", Some("tv"), 104),
        ] {
            scratch.db.execute(r#"INSERT INTO "simkl_sync_item" ("userId", "simklId", "simklType", "animeType", "tmdbId", "title", "status", "lastWatchedAt") VALUES (1, ?1, ?2, ?3, ?4, 'Watched', 'completed', CURRENT_TIMESTAMP)"#, &[Bind::Text(id.to_string()), Bind::Text(kind.to_owned()), Bind::OptText(anime.map(str::to_owned)), Bind::Int(id)]).await?;
        }
        let state = AppState::for_tests(scratch.db.clone(), &std::env::temp_dir())?;
        let settings = Settings::from_file_value(json!({}), None)?;
        let person = person(&state, &settings, 1, &Request::default(), None).await?;
        assert!(person.ctx.history.is_empty());
        for key in [("movie", 101), ("tv", 102), ("movie", 103), ("tv", 104)] {
            assert!(person.excluded.contains(&key), "{key:?}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn hidden_titles_and_mismatched_extras_never_become_picks() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("worker-hidden").await?;
        scratch.db.execute(r#"INSERT INTO "user" ("id", "email", "permissions", "userType", "avatar") VALUES (1, 'hidden@example.test', 0, 1, '')"#, &[]).await?;
        scratch.db.execute(r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (1, 'movie', 955302, 5), (2, 'movie', 955303, 6)"#, &[]).await?;
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-ai-hidden-{}",
            crate::standalone::settingsfile::uuid_v4()?
        ));
        std::fs::create_dir_all(&dir)?;
        let state = AppState::for_tests(scratch.db.clone(), &dir)?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let app = axum::Router::new().route(
            "/chat/completions",
            axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
                let idea = |title: &str| json!({"title": title, "year": 2020, "mediaType": "movie"});
                let extra = |title: &str| json!({"title": title, "year": 2020, "mediaType": "movie", "why": "Named on the web"});
                let pick = |id: &str| json!({"ref": id, "why": "Fits"});
                let answer = if body.pointer("/response_format/json_schema/name").and_then(Value::as_str) == Some("recommendation_plan") {
                    json!({"summary": "Test", "mediaTypes": ["movie"], "anime": false,
                        "titleIdeas": [idea("Hidden Test New"), idea("Hidden Test Available"), idea("Hidden Test Blocklisted")],
                        "genres": [], "keywords": [], "yearFrom": null, "yearTo": null, "webQueries": []})
                } else {
                    json!({"headline": "Test", "refinements": [],
                        "picks": [pick("m955301"), pick("m955302"), pick("m955303")],
                        "extra": [extra("Hidden Test Available"), extra("Hidden Test Missing"), extra("Hidden Test Namesake"), extra("Hidden Test Extra")]})
                };
                axum::Json(json!({"choices": [{"message": {"content": answer.to_string()}}]}))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        state
            .settings
            .update(|doc| {
                if let Some(doc) = doc.as_object_mut() {
                    doc.insert(String::from("ai"), json!({"enabled": true}));
                    doc.insert(String::from("main"), json!({"hideAvailable": true}));
                }
            })
            .await?;
        let vault = super::super::vault(&state).map_err(|e| anyhow::anyhow!("{e}"))?;
        let held = super::super::store::lock().await;
        super::super::store::save(
            &state.db,
            &vault,
            Owner::Server,
            Write {
                kind: Kind::OpenAi,
                base_url: Some(url),
                model: Some(String::from("test")),
                credentials: None,
                identity: None,
                status: Status::Ok,
            },
            &held,
        )
        .await?;
        drop(held);
        let settings = state.settings.current().await?;
        let user = CurrentUser {
            id: 1,
            permissions: 0,
            webpush_enabled: false,
            locale: None,
            show_adult: false,
        };
        let eff = super::super::effective(&state, &settings, &user)
            .await?
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        for kind in ["movie", "tv"] {
            crate::tmdb::remember_for_tests(
                &format!("/genre/{kind}/list"),
                &[("language", "en")],
                json!({"genres": []}),
            );
        }
        for (query, id, title, released) in [
            ("Hidden Test New", 955_301, "Hidden Test New", "2020"),
            (
                "Hidden Test Available",
                955_302,
                "Hidden Test Available",
                "2020",
            ),
            (
                "Hidden Test Blocklisted",
                955_303,
                "Hidden Test Blocklisted",
                "2020",
            ),
            ("Hidden Test Missing", 955_304, "Something Else", "2020"),
            ("Hidden Test Extra", 955_305, "Hidden Test: Extra", "2020"),
            (
                "Hidden Test Namesake",
                955_306,
                "Hidden Test Namesake",
                "1979",
            ),
        ] {
            for year in [Some("2020"), None] {
                let mut params = vec![
                    ("query", query),
                    ("page", "1"),
                    ("include_adult", "false"),
                    ("language", "en"),
                ];
                params.extend(year.map(|y| ("primary_release_year", y)));
                let results = if year.is_none_or(|y| y == released) {
                    json!([{"id": id, "title": title, "release_date": format!("{released}-01-01")}])
                } else {
                    json!([])
                };
                crate::tmdb::remember_for_tests(
                    "/search/movie",
                    &params,
                    json!({"results": results}),
                );
            }
        }
        let request = Request {
            prompt: String::from("Test"),
            only: Some("movie"),
            ..Request::default()
        };
        let id =
            store::create_run(&state.db, 1, &request.to_json(None), "server", Some("test")).await?;
        let result = work(&state, &settings, &user, &eff, id, &request)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        server.abort();
        let picks: Vec<i64> = result
            .get("picks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| p.get("tmdbId").and_then(Value::as_i64))
            .collect();
        assert_eq!(picks, [955_301, 955_305]);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn history_reads_jellyfin_and_anilist_only_with_consent() -> anyhow::Result<()> {
        const USER: i64 = 955_401;
        let scratch = scratch::sqlite("ai-history-sources").await?;
        let db = &scratch.db;
        db.execute(r#"INSERT INTO "user" ("id", "email", "permissions", "userType", "avatar", "jellyfinUserId", "jellyfinAuthToken", "jellyfinDeviceId") VALUES (?1, 'history@example.test', 0, 3, '', 'own-id', 'token', 'device')"#, &[Bind::Int(USER)]).await?;
        db.execute(r#"INSERT INTO "user_settings" ("userId", "anilistAccessToken", "anilistUserId") VALUES (?1, 'token', 7)"#, &[Bind::Int(USER)]).await?;
        db.execute(r#"INSERT INTO "ai_user_settings" ("userId", "useOwnConnection", "useHistory") VALUES (?1, FALSE, FALSE)"#, &[Bind::Int(USER)]).await?;
        crate::mappinglayer::synccache::seed_anilist(
            USER,
            crate::mappinglayer::synccache::AnilistSnapshot {
                entries: vec![AnilistEntry {
                    anilist_id: 1,
                    list_entry_id: None,
                    tmdb_id: 955_402,
                    media_type: MediaType::Tv,
                    status: Some(String::from("COMPLETED")),
                    rating: Some(8.5),
                    progress: None,
                    episode_count: None,
                }],
                fetched_at: crate::jsnum::now() / 1000.0,
            },
        );
        crate::tmdb::remember_title_for_tests(
            "tv",
            955_402,
            "en",
            json!({"id": 955_402, "name": "History Anime", "first_air_date": "2023-09-29"}),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let app = axum::Router::new().route(
            "/Items",
            axum::routing::get(
                |axum::extract::Query(query): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| async move {
                    let of = |key: &str| query.get(key).map(String::as_str);
                    let items = match (of("userId"), of("IncludeItemTypes")) {
                        (Some("own-id"), Some("Movie")) => {
                            json!([{"Id": "a", "Type": "Movie", "Name": "Seen Film", "ProductionYear": 1999}])
                        }
                        (Some("own-id"), Some("Episode")) => json!([
                            {"Id": "b", "Type": "Episode", "Name": "Two", "SeriesName": "Seen Show"},
                            {"Id": "c", "Type": "Episode", "Name": "One", "SeriesName": "Seen Show"},
                        ]),
                        _ => json!([]),
                    };
                    axum::Json(json!({"Items": items, "TotalRecordCount": 0}))
                },
            ),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let state = AppState::for_tests(db.clone(), &std::env::temp_dir())?;
        let settings = Settings::from_file_value(
            json!({
                "main": {"mediaServerType": 2},
                "jellyfin": {"ip": "127.0.0.1", "port": port, "urlBase": ""},
                "anilist": {"clientId": "id", "clientSecret": "secret"},
            }),
            None,
        )?;
        let without = person(&state, &settings, USER, &Request::default(), None).await?;
        assert!(without.ctx.history.is_empty(), "no consent");
        db.execute(
            r#"UPDATE "ai_user_settings" SET "useHistory" = TRUE WHERE "userId" = ?1"#,
            &[Bind::Int(USER)],
        )
        .await?;
        let with = person(&state, &settings, USER, &Request::default(), None).await?;
        server.abort();
        assert_eq!(
            with.ctx.history,
            [
                "Seen Film (1999): watched",
                "Seen Show: watched",
                "History Anime (2023): rated 8.5/10",
            ]
        );
        Ok(())
    }
}
