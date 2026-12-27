use std::path::PathBuf;

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

use super::{
    assert_supported_schema, is_missing_migrations_table_error, run, unknown_migrations, Migration,
};
use crate::db::Db;

/// What `TypeORM`'s own `runMigrations()` left in a fresh `SQLite` file, as
/// recorded from Node; a new migration updates it to the schema it leaves.
const REFERENCE: &str = include_str!("sqlite_reference.json");

fn temp_db(tag: &str) -> Result<(PathBuf, Db)> {
    let dir = std::env::temp_dir().join(format!(
        "foreseerr-dbmigrate-{tag}-{}-{}",
        std::process::id(),
        crate::clock::now_millis()
    ));
    std::fs::create_dir_all(&dir)?;
    let options = SqliteConnectOptions::new()
        .filename(dir.join("db.sqlite3"))
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal);
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_lazy_with(options);
    Ok((dir, Db::Sqlite(pool)))
}

#[tokio::test]
async fn fresh_sqlite_matches_typeorm() -> Result<()> {
    let (dir, db) = temp_db("fresh")?;
    let ran = run(&db, &super::migrations(&db)).await?;
    assert_eq!(
        ran.len(),
        super::sqlite::MIGRATIONS.len(),
        "every migration ran"
    );

    let reference: Value = serde_json::from_str(REFERENCE)?;
    let schema = db
        .rows(
            r#"SELECT "type", "name", "tbl_name", "sql" FROM sqlite_master WHERE "name" NOT LIKE 'sqlite_%' ORDER BY "type", "name""#,
            &[],
        )
        .await?;
    let schema = Value::Array(schema.into_iter().map(Value::Object).collect());
    assert_eq!(
        Some(&schema),
        reference.get("schema"),
        "sqlite_master matches"
    );
    // Two migrations share 1786200000000. TypeORM's sort keeps load order
    // for ties, and that is the glob's (directory) order in Node; the
    // compiled registry and this port use file-name order. The schema is
    // the same either way, so compare the rows as a set.
    let rows = db
        .rows(
            r#"SELECT "id", "timestamp", "name" FROM "migrations" ORDER BY "id""#,
            &[],
        )
        .await?;
    let ids: Vec<Value> = rows.iter().filter_map(|r| r.get("id").cloned()).collect();
    let expected_ids: Vec<Value> = (1..=rows.len()).map(Value::from).collect();
    assert_eq!(ids, expected_ids, "ids count up from 1");
    let mut ours: Vec<String> = rows
        .iter()
        .map(|r| {
            format!(
                "{} {}",
                r.get("timestamp").unwrap_or(&Value::Null),
                r.get("name").unwrap_or(&Value::Null)
            )
        })
        .collect();
    let mut theirs: Vec<String> = reference
        .get("migrations")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|r| {
                    format!(
                        "{} {}",
                        r.get("timestamp").unwrap_or(&Value::Null),
                        r.get("name").unwrap_or(&Value::Null)
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    ours.sort();
    theirs.sort();
    assert_eq!(ours, theirs, "the same migrations are recorded");

    assert!(
        run(&db, &super::migrations(&db)).await?.is_empty(),
        "nothing pending the second time"
    );
    assert_supported_schema(&db, &super::migrations(&db)).await?;

    db.execute(
        r#"INSERT INTO "migrations"("timestamp", "name") VALUES (?1, ?2)"#,
        &[
            crate::db::Bind::Int(1_999_999_999_999),
            crate::db::Bind::Text(String::from("FromTheFuture1999999999999")),
        ],
    )
    .await?;
    let refused = assert_supported_schema(&db, &super::migrations(&db)).await;
    assert!(refused.is_err(), "an unknown migration is refused");
    std::fs::remove_dir_all(&dir).context("cleaning up")?;
    Ok(())
}

/// `BackfillWatchAheadMonitoredAt1789700000000`: watch-ahead children from
/// before `monitoredAt` existed are dated from when they were added.
#[tokio::test]
async fn backfills_watch_ahead_monitored_at() -> Result<()> {
    let (dir, db) = temp_db("backfill")?;
    let all = super::migrations(&db);
    let before: Vec<_> = all
        .iter()
        .copied()
        .take_while(|m| m.timestamp != 1_789_700_000_000)
        .collect();
    assert!(before.len() < all.len(), "backfill migration exists");
    run(&db, &before).await?;
    for sql in [
        r#"INSERT INTO "media_request" ("id", "status", "type", "episodeSelectionType") VALUES (1, 2, 'tv', 'watchAhead'), (2, 2, 'tv', 'after')"#,
        r#"INSERT INTO "episode_request" ("requestId", "tvdbId", "seasonNumber", "episodeNumber", "createdAt", "monitoredAt") VALUES
            (1, 11, 1, 1, '2026-09-01 10:00:00', NULL),
            (1, 12, 1, 2, '2026-09-01 10:00:00', '2026-10-20 10:00:00'),
            (2, 21, 1, 1, '2026-09-01 10:00:00', NULL)"#,
    ] {
        db.execute(sql, &[]).await?;
    }
    run(&db, &all).await?;
    let rows = db
        .rows(
            r#"SELECT "tvdbId", "monitoredAt" FROM "episode_request" ORDER BY "tvdbId""#,
            &[],
        )
        .await?;
    let dates: Vec<(i64, Value)> = rows
        .iter()
        .map(|r| {
            (
                r.get("tvdbId").and_then(Value::as_i64).unwrap_or(0),
                r.get("monitoredAt").cloned().unwrap_or(Value::Null),
            )
        })
        .collect();
    assert_eq!(
        dates,
        vec![
            (11, Value::from("2026-09-01 10:00:00")),
            (12, Value::from("2026-10-20 10:00:00")),
            (21, Value::Null),
        ],
        "backfilled from createdAt, real dates kept, other selections untouched"
    );
    std::fs::remove_dir_all(&dir).context("cleaning up")?;
    Ok(())
}

/// `AddMediaPlexRatingKeys1794666022028` rebuilds `media`: its rows, ids
/// and the seasons and requests pointing at them survive, with no keys.
#[tokio::test]
async fn adds_plex_rating_keys_to_existing_media() -> Result<()> {
    let (dir, db) = temp_db("plex-keys")?;
    let all = super::migrations(&db);
    let boundary = all
        .iter()
        .position(|m| m.name == "AddMediaPlexRatingKeys1794666022028")
        .context("the migration")?;
    run(&db, all.get(..boundary).context("earlier migrations")?).await?;
    for sql in [
        r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "tvdbId", "status", "ratingKey", "ratingKey4k") VALUES (7, 'tv', 1399, 121361, 5, '100', '200')"#,
        r#"INSERT INTO "season" ("seasonNumber", "status", "mediaId") VALUES (1, 5, 7)"#,
        r#"INSERT INTO "media_request" ("status", "type", "mediaId") VALUES (2, 'tv', 7)"#,
    ] {
        db.execute(sql, &[]).await?;
    }
    // Up to this migration: later ones are not this test's.
    let through = all.get(..=boundary).context("through the migration")?;
    let ran = run(&db, through).await?;
    assert_eq!(ran, ["AddMediaPlexRatingKeys1794666022028"], "only it ran");
    let rows = db
        .rows(
            r#"SELECT "id", "tvdbId", "ratingKey", "ratingKey4k", "plexRatingKeys" FROM "media""#,
            &[],
        )
        .await?;
    let row = rows.first().context("the media row")?;
    assert_eq!(
        [
            row.get("id"),
            row.get("tvdbId"),
            row.get("ratingKey"),
            row.get("ratingKey4k"),
            row.get("plexRatingKeys")
        ],
        [
            Some(&Value::from(7)),
            Some(&Value::from(121_361)),
            Some(&Value::from("100")),
            Some(&Value::from("200")),
            None
        ],
        "the row is kept, without keys (NULL columns are left out)"
    );
    let column = db
        .scalar(
            r#"SELECT COUNT(*) FROM pragma_table_info('media') WHERE "name" = 'plexRatingKeys' AND lower("type") = 'text'"#,
            &[],
        )
        .await?;
    assert_eq!(column, 1, "the column is there");
    let linked = db
        .scalar(
            r#"SELECT COUNT(*) FROM "season" s JOIN "media_request" r ON r."mediaId" = s."mediaId" JOIN "media" m ON m."id" = s."mediaId""#,
            &[],
        )
        .await?;
    assert_eq!(linked, 1, "season and request still point at it");
    db.execute(r#"DELETE FROM "media" WHERE "id" = 7"#, &[])
        .await?;
    let left = db.scalar(r#"SELECT COUNT(*) FROM "season""#, &[]).await?;
    assert_eq!(left, 0, "the season foreign key still cascades");
    std::fs::remove_dir_all(&dir).context("cleaning up")?;
    Ok(())
}

/// `AddPerServiceRequests1798300000000` adds a column and an empty table:
/// the requests keep what this fork added to them, and none becomes a
/// service request.
#[tokio::test]
async fn adds_service_requests_to_existing_requests() -> Result<()> {
    let (dir, db) = temp_db("per-service")?;
    let all = super::migrations(&db);
    let boundary = all
        .iter()
        .position(|m| m.name == "AddPerServiceRequests1798300000000")
        .context("the migration")?;
    run(&db, all.get(..boundary).context("earlier migrations")?).await?;
    for sql in [
        r#"INSERT INTO "media" ("id", "mediaType", "tmdbId") VALUES (7, 'tv', 1399)"#,
        r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "serverId", "is4k", "episodeSelectionType", "watchAheadCount", "ongoingEpisodeRequestKey", "tvQuotaUnits", "ignoreQuota", "metadataLanguageId") VALUES (3, 2, 'tv', 7, 1, true, 'watchAhead', 4, '1399:4k', 2, true, 9)"#,
        r#"INSERT INTO "episode_request" ("requestId", "tvdbId", "seasonNumber", "episodeNumber") VALUES (3, 11, 1, 1)"#,
    ] {
        db.execute(sql, &[]).await?;
    }
    let through = all.get(..=boundary).context("through the migration")?;
    let ran = run(&db, through).await?;
    assert_eq!(ran, ["AddPerServiceRequests1798300000000"], "only it ran");
    // The rows are read with the latest columns.
    let rest = run(&db, &all).await?;
    assert_eq!(
        rest,
        [
            "AddRequestTargets1798400000000",
            "AddPlayVersion1798500000000"
        ],
        "the later ones"
    );
    let request = db.request_by_id(3).await?.context("the request")?;
    assert!(!request.is_service_request, "not a service request");
    assert_eq!(request.request_group, None, "nor made with another");
    assert_eq!(
        (
            request.episode_selection_type.as_deref(),
            request.watch_ahead_count,
            request.ongoing_episode_request_key.as_deref(),
            request.tv_quota_units,
            request.ignore_quota,
            request.metadata_language_id,
            request.server_id,
            request.is4k,
        ),
        (
            Some("watchAhead"),
            Some(4),
            Some("1399:4k"),
            2,
            true,
            Some(9),
            Some(1),
            true
        ),
        "every other column as it was"
    );
    assert_eq!(request.episodes.len(), 1, "with its episode");
    let rows = db
        .scalar(r#"SELECT COUNT(*) FROM "media_service_status""#, &[])
        .await?;
    assert_eq!(rows, 0, "no status rows");
    std::fs::remove_dir_all(&dir).context("cleaning up")?;
    Ok(())
}

#[tokio::test]
async fn missing_table_is_a_fresh_database() -> Result<()> {
    let (dir, db) = temp_db("guard")?;
    assert_supported_schema(&db, &super::migrations(&db)).await?;
    std::fs::remove_dir_all(&dir).context("cleaning up")?;
    Ok(())
}

#[test]
fn missing_table_errors() {
    assert!(
        is_missing_migrations_table_error("no such table: migrations"),
        "sqlite"
    );
    assert!(
        is_missing_migrations_table_error(
            "error returned from database: relation \"migrations\" does not exist"
        ),
        "postgres"
    );
    assert!(
        !is_missing_migrations_table_error("permission denied for table migrations"),
        "permissions fail closed"
    );
    assert!(
        !is_missing_migrations_table_error("connect ECONNREFUSED 127.0.0.1:5432"),
        "connections fail closed"
    );
    assert!(
        !is_missing_migrations_table_error("no such table: user"),
        "another table"
    );
}

#[test]
fn unknown_names() {
    const KNOWN: Migration = Migration {
        timestamp: 1,
        name: "A0000000000001",
        queries: &[],
    };
    assert_eq!(
        unknown_migrations(
            &[&KNOWN],
            vec![String::from("A0000000000001"), String::from("B")]
        ),
        vec![String::from("B")],
        "only the unknown name"
    );
}

#[test]
fn overseerr_list() {
    let list = super::overseerr_merge_migrations();
    let names: Vec<&str> = list.iter().map(|m| m.name).collect();
    assert!(
        names.contains(&"SeerrMigration1759769291608"),
        "the replacement"
    );
    assert!(!names.contains(&"UpdateWebPush1745492372230"), "replaced");
    assert!(
        !names.contains(&"AddBlacklist1699901142442"),
        "Jellyseerr-only"
    );
    assert_eq!(
        list.len(),
        super::sqlite::MIGRATIONS.len() - 11,
        "eleven dropped, one swapped"
    );
}

#[test]
fn generated_order() {
    for list in [super::sqlite::MIGRATIONS, super::postgres::MIGRATIONS] {
        assert!(
            list.windows(2)
                .all(|w| w.first().map(|m| m.timestamp) <= w.get(1).map(|m| m.timestamp)),
            "sorted by timestamp"
        );
        assert!(
            list.iter()
                .all(|m| m.name.ends_with(&m.timestamp.to_string())),
            "timestamps come from the names"
        );
    }
}

#[tokio::test]
async fn reconciles_duplicate_server_connections_before_the_unique_index() -> Result<()> {
    let (dir, db) = temp_db("ai-singleton-upgrade")?;
    let all = super::migrations(&db);
    let boundary = all
        .iter()
        .position(|m| m.name == "UniqueAiServerConnection1790100000000")
        .context("singleton migration")?;
    run(&db, all.get(..boundary).context("earlier migrations")?).await?;
    db.execute(r#"INSERT INTO "ai_connection" ("kind", "model") VALUES ('openai', 'selected'), ('openai', 'duplicate')"#, &[]).await?;
    run(&db, all.get(boundary..).context("remaining migrations")?).await?;
    assert_eq!(
        db.scalar(
            r#"SELECT CAST(COUNT(*) AS BIGINT) FROM "ai_connection" WHERE "userId" IS NULL"#,
            &[]
        )
        .await?,
        1
    );
    assert_eq!(
        crate::ai::store::load(&db, crate::ai::store::Owner::Server)
            .await?
            .and_then(|c| c.model)
            .as_deref(),
        Some("selected")
    );
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
