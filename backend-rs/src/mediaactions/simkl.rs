//! `simkl.ts`, with the user client of `server/lib/simkl.ts` and the
//! writes of `server/api/simkl`.
//!
//! History and ratings are written to Simkl, then a forced sync mirrors
//! them into `simkl_sync_item`, which the reads use.

use serde_json::{json, Map, Value};

use super::dispatcher::{Fut, MarkOptions, Provider, Thrown, Write};
use super::env::{stored_false, text, Env};
use super::score::{provider_to_stars, stars_to_provider};
use super::types::{Capabilities, Item, ProviderId, Status, FULL};
use crate::db::Bind;
use crate::mappinglayer::MediaType;

/// `syncSimklUser(userId, force)`, in this process.
///
/// # Errors
///
/// What the sync throws (it catches the upstream failures itself).
pub async fn sync(env: &Env<'_>, force: bool) -> Result<(), Thrown> {
    let body = json!({ "userId": env.user, "force": force });
    let answer = crate::routes::procstate::simklsync::answer(env.state, Some(&body)).await;
    answer
        .into_result("/simkl/sync")
        .map(drop)
        .map_err(|e| format!("{e:#}"))
}

/// `createSimklUserClient(userId)`'s client.
#[derive(Debug)]
pub struct SimklUser(crate::simklapi::Client);

/// `createSimklUserClient(userId)`.
///
/// # Errors
///
/// Not configured, not linked, database failures.
pub async fn user_client(env: &Env<'_>) -> Result<SimklUser, Thrown> {
    let client_id = crate::simklapi::effective_client_id(&env.settings).unwrap_or_default();
    if client_id.is_empty() {
        return Err(String::from(crate::simklapi::NOT_CONFIGURED));
    }
    let config = crate::simklapi::Config::new(
        &env.state.outbound,
        &client_id,
        &env.state.version.version,
        crate::simklapi::timeout_of(&env.settings),
    );
    crate::simklapi::user_client(&env.state.db, &config, env.user)
        .await
        .map(SimklUser)
}

impl SimklUser {
    /// `request(method, path, body)`.
    ///
    /// # Errors
    ///
    /// Node's Simkl errors.
    pub async fn request(
        &self,
        _env: &Env<'_>,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, Thrown> {
        self.0.request(path, body).await.map_err(|e| e.message())
    }
}

/// `{ movies | shows: [entry] }`.
fn typed_body(media_type: MediaType, entry: Value) -> Value {
    let key = match media_type {
        MediaType::Movie => "movies",
        MediaType::Tv => "shows",
    };
    let mut out = Map::new();
    out.insert(key.to_owned(), Value::Array(vec![entry]));
    Value::Object(out)
}

/// The `simkl_sync_item` rows of a TMDB media type: sync keeps anime in
/// its own `anime` type, films among them with `animeType` `movie`.
const fn type_filter(media_type: MediaType) -> &'static str {
    match media_type {
        MediaType::Movie => {
            r#"("simklType" = 'movie' OR ("simklType" = 'anime' AND "animeType" = 'movie'))"#
        }
        MediaType::Tv => {
            r#"("simklType" = 'show' OR ("simklType" = 'anime' AND ("animeType" IS NULL OR "animeType" <> 'movie')))"#
        }
    }
}

fn ids_entry(tmdb_id: i64, rating: Option<f64>) -> Value {
    let mut entry = Map::new();
    entry.insert(String::from("ids"), json!({ "tmdb": tmdb_id }));
    if let Some(rating) = rating {
        entry.insert(String::from("rating"), crate::jsval::num(rating));
    }
    Value::Object(entry)
}

/// `SimklMediaActionProvider.isAvailable(userId)`.
///
/// # Errors
///
/// Database failures.
pub async fn available(env: &Env<'_>) -> Result<bool, Thrown> {
    // Turning Simkl off keeps the users' links, so a token alone doesn't mean
    // Simkl can be used.
    let turned_off = crate::simklapi::effective_client_id(&env.settings)
        .unwrap_or_default()
        .is_empty();
    if turned_off || env.provider_off("simkl") {
        return Ok(false);
    }
    let row = env
        .user_settings(r#""simklAccessToken", "mediaActionsSimklEnabled""#)
        .await?;
    Ok(text(row.as_ref(), "simklAccessToken").is_some()
        && !stored_false(row.as_ref(), "mediaActionsSimklEnabled"))
}

/// The latest watched row of a title. Several can share a TMDB id (the
/// seasons of an anime), and Postgres would otherwise put the ones never
/// watched first.
fn status_sql(db: &crate::db::Db, media_type: MediaType) -> String {
    format!(
        r#"SELECT {} AS "lastWatchedAt", "userRating" FROM "simkl_sync_item" WHERE "userId" = ?1 AND "tmdbId" = ?2 AND {} ORDER BY "lastWatchedAt" DESC NULLS LAST LIMIT 1"#,
        crate::naivetime::select(db, "\"lastWatchedAt\""),
        type_filter(media_type)
    )
}

/// `SimklMediaActionProvider`.
#[derive(Debug)]
pub struct SimklProvider<'a> {
    env: &'a Env<'a>,
}

impl<'a> SimklProvider<'a> {
    /// For one request.
    #[must_use]
    pub const fn new(env: &'a Env<'a>) -> Self {
        Self { env }
    }

    /// `item(userId, ref)` read through `statusFrom`: the latest watched
    /// row of the title after a sync.
    async fn read(&self, item: Item) -> Result<Status, Thrown> {
        sync(self.env, false).await?;
        self.stored(item).await
    }

    /// [`Self::read`] without the sync.
    async fn stored(&self, item: Item) -> Result<Status, Thrown> {
        let db = &self.env.state.db;
        let rows = db
            .rows(
                &status_sql(db, item.media_type),
                &[Bind::Int(self.env.user), Bind::Int(item.tmdb_id)],
            )
            .await
            .map_err(|e| format!("{e:#}"))?;
        let row = rows.first();
        let watched = row
            .and_then(|r| r.get("lastWatchedAt"))
            .is_some_and(|v| !v.is_null());
        let rating = row
            .and_then(|r| r.get("userRating"))
            .filter(|v| !v.is_null())
            .map(|v| crate::jsval::number_of(Some(v)));
        Ok(Status {
            watched,
            rating,
            rating_stars: rating.map(provider_to_stars),
            error: None,
        })
    }

    async fn read_many(&self, items: &[Item]) -> Result<Vec<(Item, Status)>, Thrown> {
        sync(self.env, false).await?;
        let mut out = Vec::new();
        for item in items {
            out.push((*item, self.stored(*item).await?));
        }
        Ok(out)
    }

    async fn post(&self, client: &SimklUser, path: &str, body: &Value) -> Result<(), Thrown> {
        client.request(self.env, path, Some(body)).await.map(drop)
    }

    async fn mark(&self, item: Item, options: MarkOptions) -> Result<Status, Thrown> {
        let client = user_client(self.env).await?;
        let body = typed_body(item.media_type, ids_entry(item.tmdb_id, None));
        self.post(&client, "/sync/history", &body).await?;
        if let Some(stars) = options.rating_stars {
            let rating = stars_to_provider(stars)?;
            let body = typed_body(item.media_type, ids_entry(item.tmdb_id, Some(rating)));
            self.post(&client, "/sync/ratings", &body).await?;
        }
        sync(self.env, true).await?;
        self.stored(item).await
    }

    async fn unmark(&self, item: Item, remove_rating: bool) -> Result<Status, Thrown> {
        let client = user_client(self.env).await?;
        let body = typed_body(item.media_type, ids_entry(item.tmdb_id, None));
        self.post(&client, "/sync/history/remove", &body).await?;
        if remove_rating {
            self.post(&client, "/sync/ratings/remove", &body).await?;
        }
        sync(self.env, true).await?;
        self.stored(item).await
    }

    async fn rate(&self, item: Item, stars: f64) -> Result<Status, Thrown> {
        let client = user_client(self.env).await?;
        let rating = stars_to_provider(stars)?;
        let body = typed_body(item.media_type, ids_entry(item.tmdb_id, Some(rating)));
        self.post(&client, "/sync/ratings", &body).await?;
        sync(self.env, true).await?;
        self.stored(item).await
    }
}

impl Provider for SimklProvider<'_> {
    fn id(&self) -> ProviderId {
        ProviderId::Simkl
    }

    fn capabilities(&self) -> Capabilities {
        FULL
    }

    fn is_available(&self) -> Fut<'_, Result<bool, Thrown>> {
        Box::pin(available(self.env))
    }

    fn status(&self, item: Item) -> Fut<'_, Result<Status, Thrown>> {
        Box::pin(self.read(item))
    }

    fn statuses<'b>(&'b self, items: &'b [Item]) -> Fut<'b, Result<Vec<(Item, Status)>, Thrown>> {
        Box::pin(self.read_many(items))
    }

    fn write(&self, item: Item, write: Write) -> Fut<'_, Result<Status, Thrown>> {
        Box::pin(async move {
            match write {
                Write::Mark(options) => self.mark(item, options).await,
                Write::Unmark { remove_rating } => self.unmark(item, remove_rating).await,
                Write::Rate(stars) => self.rate(item, stars).await,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies() {
        assert_eq!(
            typed_body(MediaType::Tv, ids_entry(1399, Some(8.0))),
            json!({"shows": [{"ids": {"tmdb": 1399}, "rating": 8}]}),
            "rating body"
        );
        assert_eq!(
            typed_body(MediaType::Movie, ids_entry(550, None)),
            json!({"movies": [{"ids": {"tmdb": 550}}]}),
            "history body"
        );
    }

    #[tokio::test]
    async fn reads_anime_rows_by_their_media_type() -> anyhow::Result<()> {
        let db = crate::db::Db::Sqlite(
            sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await?,
        );
        db.execute(
            r#"CREATE TABLE "simkl_sync_item" ("simklId" varchar, "simklType" varchar, "tmdbId" integer, "animeType" varchar)"#,
            &[],
        )
        .await?;
        db.execute(
            r#"INSERT INTO "simkl_sync_item" VALUES ('show', 'show', 1, NULL), ('anime-tv', 'anime', 2, 'tv'),
               ('anime-ova', 'anime', 3, NULL), ('anime-film', 'anime', 4, 'movie'), ('film', 'movie', 5, NULL)"#,
            &[],
        )
        .await?;
        let ids = |media_type| {
            let db = db.clone();
            async move {
                let sql = format!(
                    r#"SELECT "simklId" FROM "simkl_sync_item" WHERE {} ORDER BY "tmdbId""#,
                    type_filter(media_type)
                );
                let rows = db.rows(&sql, &[]).await?;
                anyhow::Ok(
                    rows.iter()
                        .filter_map(|r| r.get("simklId").and_then(Value::as_str))
                        .map(str::to_owned)
                        .collect::<Vec<_>>(),
                )
            }
        };
        assert_eq!(
            ids(MediaType::Tv).await?,
            ["show", "anime-tv", "anime-ova"],
            "tv"
        );
        assert_eq!(
            ids(MediaType::Movie).await?,
            ["anime-film", "film"],
            "movie"
        );
        Ok(())
    }

    use crate::dbtx::scratch;

    /// User 7, linked to Simkl, whose first sync failed just now.
    async fn linked(tag: &str) -> anyhow::Result<scratch::Scratch> {
        let scratch = scratch::sqlite(tag).await?;
        scratch::run(
            &scratch.db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar") VALUES (7, 'simkl@example.test', '')"#,
                r#"INSERT INTO "user_settings" ("userId", "simklAccessToken") VALUES (7, 'token')"#,
                r#"INSERT INTO "simkl_sync_item" ("simklId", "simklType", "tmdbId", "title", "status", "userId", "lastWatchedAt", "userRating")
                   VALUES ('1', 'anime', 42, 'First', 'completed', 7, '2026-01-01 00:00:00.000', 9),
                          ('2', 'anime', 42, 'Second', 'plantowatch', 7, NULL, NULL)"#,
            ],
        )
        .await?;
        Ok(scratch)
    }

    fn state(db: &crate::db::Db, dir: &std::path::Path) -> anyhow::Result<crate::state::AppState> {
        crate::state::AppState::for_tests(db.clone(), dir)
    }

    #[tokio::test]
    async fn a_season_never_watched_does_not_hide_a_watched_one() -> anyhow::Result<()> {
        let scratch = linked("simkl-seasons").await?;
        let sql = status_sql(&scratch.db, MediaType::Tv);
        // SQLite sorts NULL last on its own; Postgres has to be told.
        assert!(sql.contains(r#""lastWatchedAt" DESC NULLS LAST"#), "{sql}");
        let rows = scratch
            .db
            .rows(&sql, &[Bind::Int(7), Bind::Int(42)])
            .await?;
        assert_eq!(
            rows.first()
                .and_then(|r| r.get("userRating"))
                .and_then(Value::as_f64),
            Some(9.0),
            "the watched season"
        );
        Ok(())
    }

    #[tokio::test]
    async fn simkl_turned_off_is_not_available() -> anyhow::Result<()> {
        let scratch = linked("simkl-off").await?;
        let state = state(&scratch.db, &std::env::temp_dir())?;
        for (simkl, expected) in [
            (json!({"enabled": true}), true),
            (json!({"enabled": false}), false),
            (json!({"enabled": false, "clientId": "own"}), false),
        ] {
            let settings =
                crate::settings::Settings::from_file_value(json!({ "simkl": simkl }), None)?;
            let env = Env {
                state: &state,
                settings: std::sync::Arc::new(settings),
                user: 7,
            };
            assert_eq!(available(&env).await, Ok(expected), "{simkl}");
        }
        Ok(())
    }
}
