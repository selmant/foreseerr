//! The upgrade matrix: a database created by an older release, with rows in
//! it, brought to this build's schema by the migrations startup runs.
//!
//! Each source is rebuilt by running only the migrations it shipped (up to
//! its cutoff), then seeded with rows written against that older table
//! shape, so the test fails when a later migration loses or mangles data,
//! not just when one fails to run.
//!
//! `SQLite` always runs. Postgres runs when `FORESEERR_UPGRADE_TEST_PG` is
//! a connection URL to a role that may create databases (CI's migration
//! job sets it); each case gets its own database there, dropped afterwards.

use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{ensure, Context, Result};
use serde_json::Map;
use serde_json::Value;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::AssertSqlSafe;

use super::{assert_supported_schema, migrations, run, Migration};
use crate::db::{Bind, Db};
use crate::dbtx::Exec;
use crate::jobs::syncutil::Tx;
use crate::libraryversions::rename_play_version;
use crate::serviceslot::{self, ServiceStatusRow, Slot};

/// Where an upgrade starts: the last migration timestamp the source shipped.
const SOURCES: [(&str, i64); 7] = [
    // Upstream Seerr at bd491c7e7ecf7d249da532f8fe9b82456ed6e42e, the
    // merge-base this fork's migration history continues from.
    ("seerr-baseline", 1_781_732_098_511),
    ("foreseerr-v0.1.0", 1_784_500_000_000),
    ("foreseerr-v0.5.0", 1_785_910_000_000),
    ("foreseerr-v0.7.0", 1_787_440_000_000),
    ("foreseerr-v0.18.2", 1_794_666_034_616),
    (NAMED_SERVERS_FIRST, 1_794_666_034_616),
    // The same preview on top of v0.18.3.
    ("named-servers-v0.18.3", 1_798_400_000_000),
];

/// A preview of the servers with a version name on top of v0.18.2, which
/// lacked a migration that comes before its own.
const NAMED_SERVERS_FIRST: &str = "named-servers-preview";
const NAMED_SERVERS: [&str; 2] = [
    "AddPerServiceRequests1798300000000",
    "AddRequestTargets1798400000000",
];

/// The rows every source is seeded with, using only columns the baseline
/// tables already have: two Plex users, an available movie with an
/// approved request, the second user's settings and a built-in slider. The
/// users name their ids, as the setup names the first administrator's.
const SEED: [&str; 6] = [
    r#"INSERT INTO "user" ("id", "email", "username", "plexId", "plexToken", "plexUsername", "userType", "permissions", "avatar")
       VALUES (1, 'legacy-admin@seerr.dev', 'legacy-admin', 1, 'legacy-token', 'legacy-admin', 1, 2, '/avatarproxy/legacy')"#,
    r#"INSERT INTO "user" ("id", "email", "username", "plexId", "plexToken", "plexUsername", "userType", "permissions", "avatar")
       VALUES (2, 'legacy-friend@seerr.dev', 'legacy-friend', 2, 'legacy-friend-token', 'legacy-friend', 1, 32, '/avatarproxy/legacy-friend')"#,
    r#"INSERT INTO "media" ("mediaType", "tmdbId", "imdbId", "status", "status4k", "serviceId", "externalServiceId")
       VALUES ('movie', 603, 'tt0133093', 5, 1, 1, 42)"#,
    r#"INSERT INTO "media_request" ("status", "type", "mediaId", "requestedById", "modifiedById", "is4k", "serverId", "profileId", "rootFolder", "languageProfileId", "tags", "isAutoRequest")
       SELECT 2, 'movie', m."id", u."id", u."id", false, 0, 4, '/movies', NULL, NULL, false
       FROM "media" m, "user" u WHERE m."tmdbId" = 603 AND u."email" = 'legacy-admin@seerr.dev'"#,
    r#"INSERT INTO "user_settings" ("userId", "locale", "discoverRegion", "watchlistSyncMovies")
       SELECT "id", 'en', 'US', true FROM "user" WHERE "email" = 'legacy-friend@seerr.dev'"#,
    r#"INSERT INTO "discover_slider" ("type", "order", "isBuiltIn", "enabled", "title")
       VALUES (1, 0, true, true, 'Trending')"#,
];

fn sqlite_db(tag: &str) -> Result<(PathBuf, Db)> {
    let dir = std::env::temp_dir().join(format!(
        "foreseerr-upgrade-{tag}-{}-{}",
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

/// The first row of `sql` as JSON (columns by name), or `None`.
async fn row(db: &Db, sql: &str) -> Result<Option<Map<String, Value>>> {
    Ok(db.rows(sql, &[]).await?.into_iter().next())
}

/// A column of a row from [`row`], NULL when absent.
fn col<'a>(row: &'a Map<String, Value>, name: &str) -> &'a Value {
    row.get(name).unwrap_or(&Value::Null)
}

/// A boolean column as `SQLite` (0/1) or Postgres (true/false) returns it.
fn flag(value: &Value) -> Option<bool> {
    value.as_bool().or_else(|| value.as_i64().map(|n| n != 0))
}

async fn upgrade(db: &Db, source: &str, cutoff: i64) -> Result<()> {
    let all = migrations(db);
    let shipped: Vec<&'static Migration> = all
        .iter()
        .copied()
        .filter(|m| m.timestamp <= cutoff)
        .collect();
    ensure!(
        !shipped.is_empty(),
        "{source}: no migrations up to {cutoff}"
    );
    run(db, &shipped)
        .await
        .context("building the source schema")?;
    for sql in SEED {
        db.execute(sql, &[])
            .await
            .with_context(|| format!("seeding the {source} schema"))?;
    }

    if db.is_postgres() && cutoff >= 1_798_200_000_000 {
        // The setup of these versions does this for the ids it names.
        db.execute(super::postgres::ADVANCE_USER_IDS, &[]).await?;
    }

    let mut left = all.len() - shipped.len();
    if source == NAMED_SERVERS_FIRST {
        let early: Vec<&'static Migration> = all
            .iter()
            .copied()
            .filter(|m| m.timestamp <= cutoff || NAMED_SERVERS.contains(&m.name))
            .collect();
        left -= run(db, &early).await.context("the preview")?.len();
    }
    let ran = run(db, &all).await.context("upgrading")?;
    assert_eq!(ran.len(), left, "{source}: every later migration ran");
    assert_supported_schema(db, &all).await?;
    assert_intact(db, source).await
}

async fn assert_intact(db: &Db, source: &str) -> Result<()> {
    let users = db.scalar(r#"SELECT COUNT(*) FROM "user""#, &[]).await?;
    assert_eq!(users, 2, "{source}: both users survive");
    let emails: Vec<Value> = db
        .rows(r#"SELECT "email" FROM "user" ORDER BY "id""#, &[])
        .await?
        .into_iter()
        .map(|r| col(&r, "email").clone())
        .collect();
    assert_eq!(
        emails,
        [
            Value::from("legacy-admin@seerr.dev"),
            Value::from("legacy-friend@seerr.dev")
        ],
        "{source}"
    );

    let media = row(
        db,
        r#"SELECT "imdbId", "status" FROM "media" WHERE "tmdbId" = 603"#,
    )
    .await?
    .context("the movie is gone")?;
    assert_eq!(col(&media, "imdbId"), "tt0133093", "{source}");
    assert_eq!(col(&media, "status"), 5, "{source}: still available");

    let request = row(
        db,
        r#"SELECT r."status", r."rootFolder", r."ignoreQuota", r."tvQuotaUnits", r."isServiceRequest"
           FROM "media_request" r JOIN "media" m ON m."id" = r."mediaId"
           WHERE m."tmdbId" = 603"#,
    )
    .await?
    .context("the request is gone")?;
    assert_eq!(col(&request, "status"), 2, "{source}: still approved");
    assert_eq!(col(&request, "rootFolder"), "/movies", "{source}");
    assert_eq!(
        flag(col(&request, "ignoreQuota")),
        Some(false),
        "{source}: ignoreQuota defaults to false for existing requests"
    );
    assert_eq!(col(&request, "tvQuotaUnits"), 0, "{source}");
    assert_eq!(
        flag(col(&request, "isServiceRequest")),
        Some(false),
        "{source}: no existing request is for a labelled server"
    );
    let episodes = db
        .scalar(r#"SELECT COUNT(*) FROM "episode_request""#, &[])
        .await?;
    assert_eq!(episodes, 0, "{source}");

    let settings = row(
        db,
        r#"SELECT s."discoverRegion", s."watchlistSyncMovies", s."traktAccessToken",
                  s."traktUserId", s."autoCompleteSkippedEpisodeEndings",
                  s."autoCompleteSkippedEpisodeThreshold", s."watchAheadEpisodeCount",
                  s."discoverFilterDefaults", s."playVersion"
           FROM "user_settings" s JOIN "user" u ON u."id" = s."userId"
           WHERE u."email" = 'legacy-friend@seerr.dev'"#,
    )
    .await?
    .context("the user settings are gone")?;
    assert_eq!(col(&settings, "discoverRegion"), "US", "{source}");
    assert_eq!(
        flag(col(&settings, "watchlistSyncMovies")),
        Some(true),
        "{source}"
    );
    for unset in [
        "traktAccessToken",
        "traktUserId",
        "autoCompleteSkippedEpisodeEndings",
        "autoCompleteSkippedEpisodeThreshold",
        "watchAheadEpisodeCount",
        "playVersion",
    ] {
        assert!(
            col(&settings, unset).is_null(),
            "{source}: {unset} starts unset"
        );
    }
    // NULL reads as no defaults, as the entity's transformer had it.
    let filters: Value = match col(&settings, "discoverFilterDefaults") {
        Value::String(text) => serde_json::from_str(text)?,
        Value::Null => serde_json::json!({}),
        other @ (Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_)) => {
            other.clone()
        }
    };
    assert_eq!(filters, serde_json::json!({}), "{source}");

    let slider = row(
        db,
        r#"SELECT "type", "sort" FROM "discover_slider" WHERE "title" = 'Trending'"#,
    )
    .await?
    .context("the slider is gone")?;
    assert_eq!(col(&slider, "type"), 1, "{source}");
    assert!(col(&slider, "sort").is_null(), "{source}");

    for index in [
        "UQ_user_settings_traktUserId",
        "IDX_media_request_active_ongoing_episode",
    ] {
        let sql = if db.is_postgres() {
            format!("SELECT COUNT(*) FROM pg_indexes WHERE indexname = '{index}' AND schemaname = current_schema()")
        } else {
            format!("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = '{index}'")
        };
        assert_eq!(db.scalar(&sql, &[]).await?, 1, "{source}: index {index}");
    }
    let foreign = if db.is_postgres() {
        r"SELECT COUNT(DISTINCT ccu.table_name) FROM information_schema.table_constraints tc
          JOIN information_schema.constraint_column_usage ccu
            ON ccu.constraint_name = tc.constraint_name AND ccu.constraint_schema = tc.constraint_schema
          WHERE tc.constraint_type = 'FOREIGN KEY' AND tc.table_name = 'media_request'
            AND tc.table_schema = current_schema() AND ccu.table_name IN ('media', 'user')"
    } else {
        r"SELECT COUNT(DISTINCT `table`) FROM pragma_foreign_key_list('media_request')
          WHERE `table` IN ('media', 'user')"
    };
    assert_eq!(
        db.scalar(foreign, &[]).await?,
        2,
        "{source}: media_request still references media and user"
    );

    // The app's own queries against the upgraded tables, which select
    // columns the raw checks above don't.
    let movie = db
        .media_by_tmdb(603, "movie")
        .await?
        .context("media_by_tmdb")?;
    let requests = db.requests_of_media(movie.id).await?;
    assert_eq!(requests.len(), 1, "{source}");
    assert_eq!(
        requests.first().map(crate::db::RequestRow::slot),
        Some(Slot::Standard),
        "{source}: still for the default copy"
    );
    check_play_version(db, source).await?;
    check_groups(db, source, movie.id).await?;
    check_service_status(db, source, movie.id).await?;
    assert!(db.user(1).await?.is_some(), "{source}");
    assert_eq!(db.discover_sliders().await?.len(), 1, "{source}");

    let added = db
        .scalar(
            r#"INSERT INTO "user" ("email", "avatar") VALUES ('new@seerr.dev', '') RETURNING CAST("id" AS BIGINT)"#,
            &[],
        )
        .await
        .context("adding a user after the upgrade")?;
    assert_eq!(added, 3, "{source}: the next free user id");
    Ok(())
}

/// The version a user plays first, stored, renamed and read back.
async fn check_play_version(db: &Db, source: &str) -> Result<()> {
    for name in ["standard", "Türkçe Dublaj"] {
        db.execute(
            r#"UPDATE "user_settings" SET "playVersion" = ?1"#,
            &[Bind::Text(String::from(name))],
        )
        .await?;
        rename_play_version(db, "türkçe dublaj", Some("Turkish")).await?;
    }
    let settings = db.user_record(2).await?.and_then(|(_, settings)| settings);
    let name = settings.and_then(|s| s.play_version);
    assert_eq!(name.as_deref(), Some("Turkish"), "{source}: played first");
    db.execute(r#"UPDATE "user_settings" SET "playVersion" = NULL"#, &[])
        .await?;
    Ok(())
}

/// The statements that read requests made together, with a group of three
/// for the seeded movie (standard, servers 1 and 2) beside the old request,
/// and one of two for a series; then those of the request targets.
async fn check_groups(db: &Db, source: &str, movie: i64) -> Result<()> {
    let old = db
        .scalar(r#"SELECT CAST("id" AS BIGINT) FROM "media_request""#, &[])
        .await?;
    let request = db.request_by_id(old).await?;
    let user = request.as_ref().and_then(|r| r.requested_by_id);
    let user = user.with_context(|| format!("{source}: the requester"))?;
    assert_eq!(request.and_then(|r| r.request_group), None, "{source}");
    let show = r#"INSERT INTO "media" ("mediaType", "tmdbId", "status") VALUES ('tv', 1399, 4) RETURNING CAST("id" AS BIGINT)"#;
    let show = db.scalar(show, &[]).await?;
    let mut ids = Vec::new();
    for (kind, media, status, server, group) in [
        ("movie", movie, 1, None, "a"),
        ("movie", movie, 1, Some(1), "a"),
        ("movie", movie, 3, Some(2), "a"),
        ("tv", show, 1, None, "b"),
        ("tv", show, 2, Some(1), "b"),
    ] {
        let insert = r#"INSERT INTO "media_request" ("status", "type", "mediaId", "requestedById", "isServiceRequest", "serverId", "requestGroup", "tvQuotaUnits", "isAutoRequest") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 2, true) RETURNING CAST("id" AS BIGINT)"#;
        let binds = [
            Bind::Int(status),
            Bind::Text(String::from(kind)),
            Bind::Int(media),
            Bind::Int(user),
            Bind::Bool(server.is_some()),
            Bind::OptInt(server),
            Bind::Text(String::from(group)),
        ];
        ids.push(db.scalar(insert, &binds).await?);
    }
    let [first, .., series, dubbed] = ids.as_slice() else {
        anyhow::bail!("{source}: five requests");
    };
    for (request, season) in [(series, 1), (series, 2), (dubbed, 2), (dubbed, 3)] {
        db.execute(
            r#"INSERT INTO "season_request" ("seasonNumber", "status", "requestId") VALUES (?1, 1, ?2)"#,
            &[Bind::Int(season), Bind::Int(*request)],
        )
        .await?;
    }
    let window = |days| crate::db::QuotaWindow::days_before(crate::clock::now_millis(), days);
    for days in [None, Some(7)] {
        let movies = db.movie_quota_used(user, window(days)).await?;
        assert_eq!(movies, 2, "{source}: the old one and the group");
        let seasons = db.tv_quota_used(user, window(days)).await?;
        assert_eq!(seasons, 3, "{source}: seasons 1 to 3");
    }
    for (statuses, sort, expected) in [
        (
            vec![1, 2, 3],
            crate::db::RequestSort::Id,
            vec![old, *first, *series],
        ),
        (
            vec![1, 2, 3],
            crate::db::RequestSort::UpdatedAt,
            vec![old, *first, *series],
        ),
        (
            vec![2],
            crate::db::RequestSort::CreatedAt,
            vec![old, *dubbed],
        ),
    ] {
        let query = crate::db::RequestListQuery {
            statuses,
            media_statuses: vec![1, 2, 3, 4, 5, 7],
            sort,
            ascending: true,
            requested_by: Some(user),
            media_type: None,
            take: 10,
            skip: 0,
        };
        let (page, total) = db.request_list(&query).await?;
        let mut listed: Vec<i64> = page.iter().map(|r| r.id).collect();
        listed.sort_unstable();
        assert_eq!(listed, expected, "{source}: {query:?}");
        assert_eq!(usize::try_from(total)?, expected.len(), "{source}: total");
    }
    let (page, total) = db.requests_of_user(user, 10, 0).await?;
    let listed: Vec<i64> = page.iter().map(|r| r.id).collect();
    assert_eq!((listed, total), (vec![*series, *first, old], 3), "{source}");
    let counts = db.request_counts().await?;
    assert_eq!(
        (
            counts.total,
            counts.pending,
            counts.approved,
            counts.declined
        ),
        (3, 2, 2, 1),
        "{source}: a group counts wherever one of it does"
    );
    let count = db.user_record(user).await?.map(|(u, _)| u.request_count);
    assert_eq!(count, Some(3), "{source}: the user's");
    assert_eq!(db.media_and_request_counts().await?, (2, 3), "{source}");
    let group = db.requests_in_groups(&[String::from("a")]).await?;
    let group: Vec<i64> = group.iter().map(|r| r.id).collect();
    assert_eq!(Some(group.as_slice()), ids.get(..3), "{source}: by id");
    let auto = crate::jobs::watchlist_sync::auto_requested(db, user, &[1399]).await?;
    let slots: Vec<Slot> = auto.into_iter().map(|(_, _, slot)| slot).collect();
    assert_eq!(slots, [Slot::Standard, Slot::Service(1)], "{source}: auto");

    let targets = r#"{"movie":["standard",1],"tv":[1]}"#;
    db.execute(
        r#"UPDATE "user" SET "requestTargets" = ?1 WHERE "id" = ?2"#,
        &[Bind::Text(String::from(targets)), Bind::Int(user)],
    )
    .await?;
    let mut tx = Tx::begin(db).await?;
    crate::requesttargets::forget_server(&mut tx, "tv", 1).await?;
    tx.commit().await?;
    let left = r#"{"movie":["standard",1],"tv":null}"#;
    let record = db
        .user_record(user)
        .await?
        .and_then(|(u, _)| u.request_targets);
    assert_eq!(record.as_deref(), Some(left), "{source}: the series server");
    let profile = db.user_profile(user).await?.and_then(|u| u.request_targets);
    assert_eq!(profile.as_deref(), Some(left), "{source}: for /auth/me");
    db.execute(
        r#"DELETE FROM "media_request" WHERE "id" != ?1"#,
        &[Bind::Int(old)],
    )
    .await?;
    db.execute(r#"DELETE FROM "media" WHERE "id" = ?1"#, &[Bind::Int(show)])
        .await?;
    Ok(())
}

/// The service status statements on this database: written twice, read
/// back, then deleted with the media row they belong to.
async fn check_service_status(db: &Db, source: &str, media_id: i64) -> Result<()> {
    let exec = &mut Exec::Db(db);
    let mut status = ServiceStatusRow {
        service_id: 1,
        status: 3,
        external_service_id: Some(42),
        external_service_slug: Some(String::from("the-matrix")),
        season_statuses: std::collections::BTreeMap::from([(1, 5)]),
    };
    serviceslot::upsert(exec, media_id, &status).await?;
    status.status = 5;
    serviceslot::upsert(exec, media_id, &status).await?;
    let services = |media: Option<crate::db::MediaRow>| media.map(|m| m.services);
    let loaded = services(db.media_by_tmdb(603, "movie").await?);
    assert_eq!(loaded, Some(vec![status]), "{source}: one row, read back");
    serviceslot::mark_gone(exec, media_id, 1).await?;
    let gone = ServiceStatusRow {
        service_id: 1,
        status: 7,
        ..ServiceStatusRow::default()
    };
    let loaded = services(db.media_by_ids(&[media_id], false).await?.pop());
    assert_eq!(loaded, Some(vec![gone]), "{source}: marked deleted");
    check_requested_copies(db, source, media_id).await?;
    for (slot, expected) in [(Slot::Standard, 1), (Slot::Uhd, 0), (Slot::Service(1), 0)] {
        let sql = format!(
            r#"SELECT CAST(COUNT(*) AS BIGINT) FROM "media_request" r WHERE {}"#,
            slot.sql("r")
        );
        assert_eq!(db.scalar(&sql, &[]).await?, expected, "{source}: {slot:?}");
    }
    db.execute(
        r#"DELETE FROM "media" WHERE "id" = ?1"#,
        &[Bind::Int(media_id)],
    )
    .await?;
    let left = r#"SELECT CAST(COUNT(*) AS BIGINT) FROM "media_service_status""#;
    assert_eq!(db.scalar(left, &[]).await?, 0, "{source}: cascades");
    Ok(())
}

/// The statements that read or close service requests, with one approved
/// request of each kind for the same movie: available as the original,
/// downloading in 4K, deleted from server 1 and never on server 2.
async fn check_requested_copies(db: &Db, source: &str, media_id: i64) -> Result<()> {
    let movie = r#"UPDATE "media" SET "status" = 5, "status4k" = 3 WHERE "id" = ?1"#;
    db.execute(movie, &[Bind::Int(media_id)]).await?;
    let original = db
        .scalar(r#"SELECT CAST("id" AS BIGINT) FROM "media_request""#, &[])
        .await?;
    let mut ids = vec![original];
    for (is4k, service, server) in [(true, false, 5), (false, true, 1), (false, true, 2)] {
        let insert = r#"INSERT INTO "media_request" ("status", "type", "mediaId", "is4k", "isServiceRequest", "serverId") VALUES (2, 'movie', ?1, ?2, ?3, ?4) RETURNING CAST("id" AS BIGINT)"#;
        let binds = [
            Bind::Int(media_id),
            Bind::Bool(is4k),
            Bind::Bool(service),
            Bind::Int(server),
        ];
        ids.push(db.scalar(insert, &binds).await?);
    }
    let mut listed = Vec::new();
    for status in [5, 3, 7, 1] {
        let query = crate::db::RequestListQuery {
            statuses: vec![2],
            media_statuses: vec![status],
            sort: crate::db::RequestSort::Id,
            ascending: true,
            requested_by: None,
            media_type: Some(String::from("movie")),
            take: 10,
            skip: 0,
        };
        let (page, total) = db.request_list(&query).await?;
        assert_eq!(total, 1, "{source}: one request at {status}");
        listed.extend(page.iter().map(|r| r.id));
    }
    assert_eq!(listed, ids, "{source}: each by the status of its own copy");
    let counts = db.request_counts().await?;
    assert_eq!(
        (counts.approved, counts.available, counts.processing),
        (4, 1, 3),
        "{source}: only the original is there"
    );

    let highest = |labelled| serviceslot::highest_used_id(db, "movie", labelled);
    assert_eq!(highest(true).await?, 5, "{source}: any server's id");
    assert_eq!(highest(false).await?, 2, "{source}: a labelled server's id");
    serviceslot::retire(db, "movie", 1).await?;
    let mut statuses = Vec::new();
    for id in ids {
        statuses.push(db.request_by_id(id).await?.map(|r| r.status));
    }
    assert_eq!(
        statuses,
        [Some(2), Some(2), Some(3), Some(2)],
        "{source}: only that server's request is declined"
    );
    let left = r#"SELECT CAST(COUNT(*) AS BIGINT) FROM "media_service_status""#;
    assert_eq!(db.scalar(left, &[]).await?, 0, "{source}: its status goes");
    let added = r#"DELETE FROM "media_request" WHERE "id" != ?1"#;
    db.execute(added, &[Bind::Int(original)]).await?;
    let again = ServiceStatusRow {
        service_id: 1,
        status: 5,
        ..ServiceStatusRow::default()
    };
    serviceslot::upsert(&mut Exec::Db(db), media_id, &again).await?;
    check_awaited_copy(db, source, media_id).await
}

/// The statements that make a labelled server's row wait for an approved
/// request and stop doing so, on servers 3 (nothing there) and 1 (there).
async fn check_awaited_copy(db: &Db, source: &str, media_id: i64) -> Result<()> {
    let exec = &mut Exec::Db(db);
    let slug = Some(String::from("the-matrix"));
    serviceslot::mark_processing(exec, media_id, 3, &[2], Some((Some(7), slug.clone()))).await?;
    serviceslot::mark_processing(exec, media_id, 3, &[2], None).await?;
    serviceslot::mark_processing(exec, media_id, 1, &[], None).await?;
    let row = |id: i64| async move {
        let media = db.media_by_ids(&[media_id], false).await?.pop();
        anyhow::Ok(media.and_then(|m| m.service(id).cloned()))
    };
    let mut waiting = ServiceStatusRow {
        service_id: 3,
        status: 3,
        external_service_id: Some(7),
        external_service_slug: slug,
        season_statuses: std::collections::BTreeMap::from([(2, 3)]),
    };
    assert_eq!(row(3).await?.as_ref(), Some(&waiting), "{source}: waits");
    let there = row(1).await?.map(|r| r.status);
    assert_eq!(there, Some(5), "{source}: what is there stays so");
    let (sql, binds) = serviceslot::release(media_id, &waiting, Some(&[2]))
        .with_context(|| format!("{source}: nothing to release"))?;
    db.execute(&sql, &binds).await?;
    waiting.status = 1;
    waiting.season_statuses.insert(2, 1);
    assert_eq!(row(3).await?, Some(waiting), "{source}: waits no more");
    check_awaited_together(db, source, media_id).await
}

/// Two approvals at once for different seasons on server 4: with no row
/// yet, then with one.
async fn check_awaited_together(db: &Db, source: &str, media_id: i64) -> Result<()> {
    for (first, second) in [(1, 2), (3, 4)] {
        let mut tx = Tx::begin(db).await?;
        serviceslot::mark_processing(&mut Exec::Tx(&mut tx), media_id, 4, &[first], None).await?;
        let other = {
            let db = db.clone();
            tokio::spawn(async move {
                let mut tx = Tx::begin(&db).await?;
                let exec = &mut Exec::Tx(&mut tx);
                serviceslot::mark_processing(exec, media_id, 4, &[second], None).await?;
                tx.commit().await
            })
        };
        // Time for the other one to read what is there.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        tx.commit().await?;
        other.await??;
        let media = db.media_by_ids(&[media_id], false).await?.pop();
        let row = media
            .as_ref()
            .and_then(|m| m.service(4))
            .with_context(|| format!("{source}: the row of server 4"))?;
        for season in [first, second] {
            assert_eq!(
                row.season_statuses.get(&season),
                Some(&3),
                "{source}: season {season} waits: {row:?}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn sqlite_upgrades_keep_data() -> Result<()> {
    for (source, cutoff) in SOURCES {
        let (dir, db) = sqlite_db(source)?;
        let result = upgrade(&db, source, cutoff).await;
        if let Db::Sqlite(pool) = &db {
            pool.close().await;
        }
        result.with_context(|| format!("upgrading from {source}"))?;
        std::fs::remove_dir_all(&dir).context("cleaning up")?;
    }
    Ok(())
}

#[tokio::test]
async fn postgres_upgrades_keep_data() -> Result<()> {
    let Ok(url) = std::env::var("FORESEERR_UPGRADE_TEST_PG") else {
        return Ok(());
    };
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .context("connecting to FORESEERR_UPGRADE_TEST_PG")?;
    for (source, cutoff) in SOURCES {
        let name = format!(
            "upgrade_{}_{}",
            source.replace(['-', '.'], "_"),
            std::process::id()
        );
        for sql in [
            format!(r#"DROP DATABASE IF EXISTS "{name}""#),
            format!(r#"CREATE DATABASE "{name}""#),
        ] {
            sqlx::raw_sql(AssertSqlSafe(sql)).execute(&admin).await?;
        }
        let options = PgConnectOptions::from_str(&url)?.database(&name);
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await?;
        let db = Db::Postgres(pool);
        let result = upgrade(&db, source, cutoff).await;
        if let Db::Postgres(pool) = &db {
            pool.close().await;
        }
        result.with_context(|| format!("upgrading from {source}"))?;
        sqlx::raw_sql(AssertSqlSafe(format!(r#"DROP DATABASE "{name}""#)))
            .execute(&admin)
            .await?;
    }
    Ok(())
}
