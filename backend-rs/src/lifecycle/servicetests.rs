//! Approving, retrying and deleting requests for a labelled server's copy,
//! against two servers on this machine. Whatever happens to such a request,
//! what describes the default copy stays byte for byte the same.

use super::*;

use serde_json::json;

use crate::dbtx::scratch::{self, ints, Scratch};
use crate::fakearr::{default_copies, eventually, notifications, service_rows, FakeArr};

const REQUESTS: &str = r#"SELECT "status" FROM "media_request" ORDER BY "id""#;

/// TMDB ids of these tests alone: the answers are cached for the process.
const MOVIE: i64 = 9_910_001;
const SHOW: i64 = 9_910_002;
const SHOW_WITHOUT_TVDB: i64 = 9_910_003;
/// The show's TVDB id.
const TVDB: i64 = 9_910_102;

/// A default server (0) and a labelled one (1), both a Radarr and a Sonarr,
/// where the notifications go, and the hooks over them.
struct Kit {
    scratch: Scratch,
    original: FakeArr,
    dub: FakeArr,
    hook: FakeArr,
    lc: Lc,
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
    /// A movie (media 1) and a series (media 2) whose original is there, as
    /// found by a scan of server 0 and Jellyfin.
    async fn new(tag: &str) -> Result<Self> {
        for (kind, id, title) in [
            (
                "movie",
                MOVIE,
                json!({ "id": MOVIE, "title": "Film", "release_date": "1999-10-15" }),
            ),
            (
                "tv",
                SHOW,
                json!({
                    "id": SHOW, "name": "Show", "first_air_date": "2011-04-17",
                    "external_ids": { "tvdb_id": TVDB },
                }),
            ),
            (
                "tv",
                SHOW_WITHOUT_TVDB,
                json!({ "id": SHOW_WITHOUT_TVDB, "name": "Lost", "first_air_date": "2004-09-22" }),
            ),
        ] {
            crate::tmdb::remember_title_for_tests(kind, id, "en", title);
        }
        let scratch = scratch::sqlite(tag).await?;
        let seed = [
            String::from(
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (1, 'owner@example.test', '', 2)"#,
            ),
            format!(
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "tvdbId", "status", "serviceId", "externalServiceId", "externalServiceSlug", "jellyfinMediaId", "updatedAt") VALUES
                    (1, 'movie', {MOVIE}, NULL, 5, 0, 11, 'film', 'jf-film', '2020-01-01 00:00:00'),
                    (2, 'tv', {SHOW}, {TVDB}, 5, 0, 12, 'show', 'jf-show', '2020-01-01 00:00:00'),
                    (3, 'tv', {SHOW_WITHOUT_TVDB}, NULL, 5, NULL, NULL, NULL, 'jf-lost', '2020-01-01 00:00:00')"#
            ),
            String::from(
                r#"INSERT INTO "season" ("seasonNumber", "status", "mediaId", "updatedAt") VALUES
                    (1, 5, 2, '2020-01-01 00:00:00'), (2, 5, 2, '2020-01-01 00:00:00'), (1, 5, 3, '2020-01-01 00:00:00')"#,
            ),
        ];
        for sql in &seed {
            scratch.db.execute(sql, &[]).await?;
        }
        let original = FakeArr::start(vec![
            json!({ "id": 11, "tmdbId": MOVIE, "title": "Film", "hasFile": true, "monitored": true }),
        ])
        .await?;
        let dub = FakeArr::start(Vec::new()).await?;
        let hook = FakeArr::start(Vec::new()).await?;
        let servers = json!([original.entry(0, None), dub.entry(1, Some("Dub"))]);
        let settings = json!({
            "main": { "mediaServerType": 2 },
            "jellyfin": { "externalHostname": "http://jellyfin.test", "serverId": "s" },
            "radarr": servers, "sonarr": servers, "notifications": notifications(&hook),
        });
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-{tag}-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), settings.to_string())?;
        let lc = Lc {
            state: Arc::new(AppState::for_tests(scratch.db.clone(), &dir)?),
            settings: Arc::new(Settings::from_file_value(settings, None)?),
        };
        Ok(Self {
            scratch,
            original,
            dub,
            hook,
            lc,
            dir,
        })
    }

    /// A pending request for `media_id` by user 1: for server 1's copy, or
    /// the default one.
    async fn request(&self, id: i64, media_id: i64, service: bool, seasons: &[i64]) -> Result<()> {
        let kind = if media_id == 1 { "movie" } else { "tv" };
        let server = if service { "1" } else { "NULL" };
        let db = &self.scratch.db;
        db.execute(
            &format!(r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "isServiceRequest", "serverId") VALUES ({id}, 1, '{kind}', {media_id}, 1, {service}, {server})"#),
            &[],
        )
        .await?;
        for season in seasons {
            db.execute(
                &format!(r#"INSERT INTO "season_request" ("seasonNumber", "status", "requestId") VALUES ({season}, 1, {id})"#),
                &[],
            )
            .await?;
        }
        Ok(())
    }

    /// Save a request with this status, hooks included.
    async fn decide(&self, id: i64, status: i64) -> Result<()> {
        let mut e = self.lc.load(id).await?.context("the request")?;
        e.row.status = status;
        self.lc.save(&mut e).await
    }

    /// Wait until the add of a title is recorded on its status row.
    async fn recorded(&self) -> Result<()> {
        let db = &self.scratch.db;
        eventually("recording the add", || async {
            Ok(!ints(
                db,
                r#"SELECT "serviceId" FROM "media_service_status" WHERE "externalServiceId" IS NOT NULL"#,
            )
            .await?
            .is_empty())
        })
        .await
    }

    /// Wait for the notification `event`; what it carried.
    async fn event(&self, event: &str) -> Result<Value> {
        let find = || {
            self.hook
                .hooks()
                .into_iter()
                .find(|h| h.get("event").and_then(Value::as_str) == Some(event))
        };
        eventually(event, || async { Ok(find().is_some()) }).await?;
        find().context("the notification")
    }
}

#[tokio::test]
async fn an_approved_dub_goes_to_its_own_server_only() -> Result<()> {
    let kit = Kit::new("lifecycle-send").await?;
    let db = &kit.scratch.db;
    kit.request(1, 1, true, &[]).await?;
    kit.request(2, 2, true, &[1]).await?;
    let before = default_copies(db).await?;

    kit.decide(1, APPROVED).await?;
    kit.recorded().await?;
    assert_eq!(kit.dub.writes(), ["POST /movie"], "added once, to the dub");
    assert_eq!(service_rows(db).await?, ["1:1=3"], "its row is processing");
    kit.event("Movie Request Approved (Dub)").await?;

    kit.decide(2, APPROVED).await?;
    eventually("the add", || async { Ok(kit.dub.writes().len() == 2) }).await?;
    eventually("recording the series", || async {
        Ok(ints(
            db,
            r#"SELECT "externalServiceId" FROM "media_service_status" WHERE "mediaId" = 2"#,
        )
        .await?
            == [102])
    })
    .await?;
    assert_eq!(
        service_rows(db).await?,
        ["1:1=3", r#"2:1=3 {"1":3}"#],
        "and the requested season"
    );
    assert_eq!(ints(db, REQUESTS).await?, [APPROVED, APPROVED], "both wait");
    assert!(
        kit.original.calls().is_empty(),
        "the default server isn't even asked: {:?}",
        kit.original.calls()
    );
    assert_eq!(
        default_copies(db).await?,
        before,
        "the original is untouched"
    );
    Ok(())
}

#[tokio::test]
async fn an_available_dub_completes_on_approval() -> Result<()> {
    let kit = Kit::new("lifecycle-available").await?;
    let db = &kit.scratch.db;
    kit.request(1, 1, true, &[]).await?;
    kit.request(2, 2, true, &[1]).await?;
    kit.request(3, 2, true, &[1, 2]).await?;
    scratch::run(
        db,
        &[
            r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status", "seasonStatuses") VALUES (1, 1, 5, NULL), (2, 1, 5, '{"1":5}')"#,
        ],
    )
    .await?;
    let before = default_copies(db).await?;
    for id in [1, 2] {
        kit.decide(id, APPROVED).await?;
    }
    assert_eq!(
        ints(db, REQUESTS).await?,
        [COMPLETED, COMPLETED, PENDING],
        "nothing to send"
    );
    assert!(kit.dub.calls().is_empty(), "nothing was");
    let available = kit.event("Movie Request Now Available (Dub)").await?;
    assert_eq!(
        available.get("watchUrl"),
        None,
        "the only link there is opens the original"
    );
    kit.event("Series Request Now Available (Dub)").await?;

    // Season 1 is all the dub server has, but not all this asks for.
    kit.decide(3, APPROVED).await?;
    kit.recorded().await?;
    assert_eq!(kit.dub.writes(), ["POST /series"], "season 2 is wanted");
    assert_eq!(
        service_rows(db).await?,
        ["1:1=5", r#"2:1=5 {"1":5,"2":3}"#],
        "what is there stays available"
    );
    assert!(kit.original.calls().is_empty(), "never the default server");
    assert_eq!(
        default_copies(db).await?,
        before,
        "the original is untouched"
    );
    Ok(())
}

#[tokio::test]
async fn a_dub_without_its_server_fails_and_goes_nowhere_else() -> Result<()> {
    let mut kit = Kit::new("lifecycle-gone").await?;
    kit.request(1, 1, true, &[]).await?;
    kit.request(2, 2, true, &[1]).await?;
    // Deleted, or no longer a labelled server: the id alone is not enough.
    for dub in [json!([]), json!([kit.dub.entry(1, None)])] {
        let mut servers = vec![kit.original.entry(0, None)];
        servers.extend(dub.as_array().cloned().unwrap_or_default());
        kit.lc.settings = Arc::new(Settings::from_file_value(
            json!({ "radarr": servers, "sonarr": servers }),
            None,
        )?);
        let db = &kit.scratch.db;
        let before = default_copies(db).await?;
        for id in [1, 2] {
            // Approved, then retried.
            for _ in 0..2 {
                kit.decide(id, APPROVED).await?;
                let status = db.request_by_id(id).await?.map(|r| r.status);
                assert_eq!(status, Some(FAILED), "request {id} has nowhere to go");
            }
        }
        assert!(kit.original.calls().is_empty(), "not the default server");
        assert!(kit.dub.calls().is_empty(), "nor the unlabelled one");
        assert_eq!(
            default_copies(db).await?,
            before,
            "the original is untouched"
        );
        assert!(service_rows(db).await?.is_empty(), "no row waits for it");
    }
    Ok(())
}

#[tokio::test]
async fn a_dub_that_cant_be_added_keeps_the_title() -> Result<()> {
    let kit = Kit::new("lifecycle-refused").await?;
    let db = &kit.scratch.db;
    kit.request(1, 3, true, &[1]).await?;
    kit.request(2, 3, false, &[1]).await?;
    kit.request(3, 1, true, &[]).await?;
    let before = default_copies(db).await?;
    // Neither TMDB nor Sonarr knows a TVDB id.
    kit.decide(1, APPROVED).await?;
    assert_eq!(
        ints(db, REQUESTS).await?,
        [FAILED, PENDING, PENDING],
        "only its own request"
    );
    kit.event("Series Request Failed (Dub)").await?;

    // Nor does a lookup that fails say that there is none.
    kit.dub.fail("/series/lookup");
    kit.decide(1, APPROVED).await?;
    assert_eq!(
        ints(db, REQUESTS).await?,
        [FAILED, PENDING, PENDING],
        "it can be retried"
    );

    kit.dub.fail("/movie");
    kit.decide(3, APPROVED).await?;
    eventually("the failure", || async {
        Ok(ints(db, REQUESTS).await? == [FAILED, PENDING, FAILED])
    })
    .await?;
    kit.event("Movie Request Failed (Dub)").await?;
    assert!(kit.dub.writes().is_empty(), "nothing was added");
    assert!(kit.original.calls().is_empty(), "nor tried elsewhere");
    assert_eq!(
        default_copies(db).await?,
        before,
        "the original is untouched"
    );
    Ok(())
}

#[tokio::test]
async fn an_original_that_cant_be_added_keeps_the_dub_requests() -> Result<()> {
    // Made together with the dub's, beside one of somebody else, or beside
    // a dub that is there already.
    for case in ["group", "request", "copy"] {
        let kit = Kit::new(&format!("lifecycle-original-lost-{case}")).await?;
        let db = &kit.scratch.db;
        // Only the dub's Sonarr knows the show.
        kit.dub.set_titles(vec![json!({
            "id": 7, "tvdbId": SHOW_WITHOUT_TVDB, "tmdbId": SHOW_WITHOUT_TVDB, "title": "Lost",
            "monitored": true, "seasons": [{ "seasonNumber": 1, "monitored": false }],
        })]);
        scratch::run(db, &[r#"UPDATE "media" SET "status" = 2 WHERE "id" = 3"#]).await?;
        kit.request(1, 3, false, &[1]).await?;
        if case == "copy" {
            scratch::run(
                db,
                &[r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status", "seasonStatuses") VALUES (3, 1, 5, '{"1":5}')"#],
            )
            .await?;
        } else {
            kit.request(2, 3, true, &[1]).await?;
        }
        if case == "group" {
            scratch::run(db, &[r#"UPDATE "media_request" SET "requestGroup" = 'a'"#]).await?;
            let mut group = Vec::new();
            for id in [1, 2] {
                let mut e = kit.lc.load(id).await?.context("the request")?;
                e.row.status = APPROVED;
                group.push(e);
            }
            kit.lc.save_all(&mut group).await?;
            kit.recorded().await?;
            assert!(!kit.dub.writes().is_empty(), "the dub is still sent");
        } else {
            kit.decide(1, APPROVED).await?;
        }
        let expected: &[i64] = match case {
            "group" => &[FAILED, APPROVED],
            "request" => &[FAILED, PENDING],
            _ => &[FAILED],
        };
        assert_eq!(ints(db, REQUESTS).await?, expected, "{case}");
        kit.event("Series Request Failed").await?;
        assert_eq!(
            ints(db, r#"SELECT "id" FROM "media" WHERE "id" = 3"#).await?,
            [3],
            "{case}: the title stays"
        );
    }

    // Nor is it deleted with nothing of a dub to lose.
    let kit = Kit::new("lifecycle-original-lost-alone").await?;
    let db = &kit.scratch.db;
    scratch::run(db, &[r#"UPDATE "media" SET "status" = 2 WHERE "id" = 3"#]).await?;
    kit.request(1, 3, false, &[1]).await?;
    kit.decide(1, APPROVED).await?;
    assert_eq!(ints(db, REQUESTS).await?, [FAILED], "to be retried");
    assert_eq!(
        ints(db, r#"SELECT "id" FROM "media" ORDER BY "id""#).await?,
        [1, 2, 3],
        "beside its title"
    );
    Ok(())
}

#[tokio::test]
async fn a_tvdb_id_found_by_the_dub_server_is_kept_on_the_media_row() -> Result<()> {
    for taken in [false, true] {
        let kit = Kit::new(&format!("lifecycle-tvdb-{taken}")).await?;
        let db = &kit.scratch.db;
        // Its Sonarr knows the show by both ids (here the same number).
        kit.dub.set_titles(vec![json!({
            "id": 7, "tvdbId": SHOW_WITHOUT_TVDB, "tmdbId": SHOW_WITHOUT_TVDB, "title": "Lost",
            "monitored": true, "seasons": [{ "seasonNumber": 1, "monitored": false }],
        })]);
        if taken {
            db.execute(
                &format!(r#"UPDATE "media" SET "tvdbId" = {SHOW_WITHOUT_TVDB} WHERE "id" = 2"#),
                &[],
            )
            .await?;
        }
        kit.request(1, 3, true, &[1]).await?;
        let before = default_copies(db).await?;
        kit.decide(1, APPROVED).await?;
        kit.recorded().await?;
        assert_eq!(ints(db, REQUESTS).await?, [APPROVED], "sent");
        assert_eq!(service_rows(db).await?, [r#"3:1=3 {"1":3}"#], "processing");
        if !taken {
            // The scans match the series by it. It names the title, not
            // one of its copies.
            let kept = r#"SELECT COALESCE("tvdbId", 0) FROM "media" WHERE "id" = 3"#;
            assert_eq!(ints(db, kept).await?, [SHOW_WITHOUT_TVDB], "remembered");
            scratch::run(
                db,
                &[r#"UPDATE "media" SET "tvdbId" = NULL WHERE "id" = 3"#],
            )
            .await?;
        }
        assert_eq!(
            default_copies(db).await?,
            before,
            "nothing else changed; an id another title has isn't taken from it"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_standard_request_beside_a_labelled_server_is_as_before() -> Result<()> {
    let kit = Kit::new("lifecycle-standard").await?;
    let db = &kit.scratch.db;
    kit.original.set_titles(Vec::new());
    scratch::run(
        db,
        &[r#"UPDATE "media" SET "status" = 1, "serviceId" = NULL, "externalServiceId" = NULL WHERE "id" = 1"#],
    )
    .await?;
    kit.request(1, 1, false, &[]).await?;
    kit.decide(1, APPROVED).await?;
    eventually("recording the add", || async {
        Ok(ints(
            db,
            r#"SELECT "externalServiceId" FROM "media" WHERE "id" = 1"#,
        )
        .await?
            == [101])
    })
    .await?;
    assert_eq!(kit.original.writes(), ["POST /movie"], "the default server");
    assert!(kit.dub.calls().is_empty(), "not the labelled one");
    assert_eq!(
        ints(
            db,
            r#"SELECT "status" * 10 + "serviceId" FROM "media" WHERE "id" = 1"#
        )
        .await?,
        [30],
        "processing on server 0"
    );
    assert!(service_rows(db).await?.is_empty(), "no service row");
    kit.event("Movie Request Approved").await?;

    scratch::run(db, &[r#"UPDATE "media" SET "status" = 5"#]).await?;
    kit.decide(1, COMPLETED).await?;
    let available = kit.event("Movie Request Now Available").await?;
    assert!(
        available.get("watchUrl").is_some(),
        "with a link to watch it: {available}"
    );
    Ok(())
}

/// Run what deleting request `id`, with `removed`, writes beside it.
async fn remove(kit: &Kit, id: i64, removed: &[i64]) -> Result<()> {
    let db = &kit.scratch.db;
    let e = kit.lc.load(id).await?.context("the request")?;
    for (sql, binds) in after_remove(db, &e, removed).await? {
        assert!(
            sql.starts_with(r#"UPDATE "media_service_status""#),
            "only the server's row: {sql}"
        );
        db.execute(&sql, &binds).await?;
    }
    Ok(())
}

#[tokio::test]
async fn deleting_a_dub_request_stops_its_row_waiting() -> Result<()> {
    let kit = Kit::new("lifecycle-delete").await?;
    let db = &kit.scratch.db;
    kit.request(1, 1, true, &[]).await?;
    kit.request(2, 2, true, &[1, 2]).await?;
    kit.request(3, 2, true, &[2, 3]).await?;
    kit.request(4, 2, false, &[1]).await?;
    let before = default_copies(db).await?;
    let rows = [
        r#"DELETE FROM "media_service_status""#,
        r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status", "seasonStatuses") VALUES (1, 1, 3, NULL), (1, 2, 3, NULL), (2, 1, 3, '{"1":3,"2":3,"3":3}')"#,
    ];
    scratch::run(db, &rows).await?;
    remove(&kit, 1, &[1]).await?;
    remove(&kit, 2, &[2]).await?;
    assert_eq!(
        service_rows(db).await?,
        ["1:1=1", "1:2=3", r#"2:1=3 {"1":1,"2":3,"3":3}"#],
        "the movie on that server, and the season nobody else asks for"
    );

    // Both at once, as when their user is deleted.
    scratch::run(db, &rows).await?;
    for id in [2, 3] {
        remove(&kit, id, &[2, 3]).await?;
    }
    assert_eq!(
        service_rows(db).await?.last().map(String::as_str),
        Some(r#"2:1=1 {"1":1,"2":1,"3":1}"#),
        "nothing is waited for"
    );

    // What is there stays, and so does a movie someone else asks for.
    kit.request(5, 1, true, &[]).await?;
    scratch::run(
        db,
        &[
            r#"UPDATE "media_service_status" SET "status" = 3 WHERE "mediaId" = 1"#,
            r#"UPDATE "media_service_status" SET "status" = 4, "seasonStatuses" = '{"1":5,"2":3}' WHERE "mediaId" = 2"#,
        ],
    )
    .await?;
    remove(&kit, 1, &[1]).await?;
    remove(&kit, 2, &[2, 3]).await?;
    assert_eq!(
        service_rows(db).await?,
        ["1:1=3", "1:2=3", r#"2:1=4 {"1":5,"2":1}"#],
        "season 1 is still there"
    );
    assert_eq!(
        default_copies(db).await?,
        before,
        "the original is untouched"
    );
    Ok(())
}

#[tokio::test]
async fn only_an_approved_request_makes_its_row_wait() -> Result<()> {
    let kit = Kit::new("lifecycle-await").await?;
    let db = &kit.scratch.db;
    kit.request(1, 1, true, &[]).await?;
    let row = db.request_by_id(1).await?.context("request 1")?;
    // Its add comes back after the request was closed or deleted.
    for status in [DECLINED, FAILED, COMPLETED] {
        db.execute(
            &format!(r#"UPDATE "media_request" SET "status" = {status}"#),
            &[],
        )
        .await?;
        await_copy(db, &row, 1, 1, Some((Some(9), None))).await?;
        assert!(service_rows(db).await?.is_empty(), "closed as {status}");
    }
    scratch::run(db, &[r#"UPDATE "media_request" SET "status" = 2"#]).await?;
    await_copy(db, &row, 1, 1, Some((Some(9), Some(String::from("film"))))).await?;
    // The approval's own write comes second: it knows no ids.
    await_copy(db, &row, 1, 1, None).await?;
    let ids = r#"SELECT "externalServiceId" FROM "media_service_status""#;
    assert_eq!(ints(db, ids).await?, [9], "the id is kept");
    scratch::run(db, &[r#"UPDATE "media_service_status" SET "status" = 7"#]).await?;
    await_copy(db, &row, 1, 1, None).await?;
    assert_eq!(service_rows(db).await?, ["1:1=3"], "asked for again");
    Ok(())
}

#[tokio::test]
async fn a_season_the_dub_server_cant_have_isnt_waited_for() -> Result<()> {
    let kit = Kit::new("lifecycle-left-out-dub").await?;
    let db = &kit.scratch.db;
    kit.request(1, 2, true, &[1, 2]).await?;
    let before = default_copies(db).await?;
    kit.decide(1, APPROVED).await?;
    kit.recorded().await?;
    let e = kit.lc.load(1).await?.context("request 1")?;
    kit.lc.fail_left_out_seasons(&e, SHOW, &[2], "dvd").await?;
    assert_eq!(
        ints(
            db,
            r#"SELECT "status" FROM "season_request" ORDER BY "seasonNumber""#
        )
        .await?,
        [APPROVED, FAILED],
        "season 2 can't come"
    );
    assert_eq!(
        service_rows(db).await?,
        [r#"2:1=3 {"1":3,"2":1}"#],
        "and its row says so"
    );
    assert_eq!(
        default_copies(db).await?,
        before,
        "the original is untouched"
    );
    Ok(())
}

#[tokio::test]
async fn notifications_name_the_labelled_server() -> Result<()> {
    let kit = Kit::new("lifecycle-names").await?;
    kit.request(1, 1, true, &[]).await?;
    kit.request(2, 1, false, &[]).await?;
    for (id, label) in [(1, Some("Dub")), (2, None)] {
        let e = kit.lc.load(id).await?.context("the request")?;
        assert_eq!(
            kit.lc.service_label(&e).as_deref(),
            label,
            "request {id} is for this server's copy"
        );
        let media = e.media.clone().context("media 1")?;
        assert_eq!(
            kit.lc.watch_url(&media, &e).is_none(),
            label.is_some(),
            "a link to the original only for the original's request"
        );
        let text = String::from("Movie Request Approved");
        let payload = Payload {
            event: Some(labelled_event(text, label)),
            media: Some(media),
            request: Some(e.info(label.map(str::to_owned))),
            ..Payload::default()
        };
        let env = notify::Env {
            state: Arc::clone(&kit.lc.state),
            settings: Arc::clone(&kit.lc.settings),
        };
        let push = notify::webpush::push_payload(&env, Kind::MediaApproved, &payload, None);
        let expected = if label.is_some() {
            "Your Dub movie request has been approved."
        } else {
            "Your movie request has been approved."
        };
        assert_eq!(
            push.get("message").and_then(Value::as_str),
            Some(expected),
            "the label stands where 4K does"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_server_no_longer_configured_still_has_a_name() -> Result<()> {
    let kit = Kit::new("lifecycle-nameless").await?;
    kit.request(1, 1, true, &[]).await?;
    kit.request(2, 1, false, &[]).await?;
    let mut e = kit.lc.load(1).await?.context("request 1")?;
    for (server, name) in [(Some(3), "server 3"), (None, "unknown server")] {
        e.row.server_id = server;
        assert_eq!(
            kit.lc.service_label(&e).as_deref(),
            Some(name),
            "{server:?}"
        );
    }
    let mut original = kit.lc.load(2).await?.context("request 2")?;
    original.row.server_id = Some(3);
    assert_eq!(
        kit.lc.service_label(&original),
        None,
        "the default copy needs none"
    );
    Ok(())
}

/// The types of the notifications sent, with their events, once there are
/// `count`.
async fn told(kit: &Kit, count: usize) -> Result<Vec<String>> {
    eventually("the notifications", || async {
        Ok(kit.hook.hooks().len() >= count)
    })
    .await?;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let text = |hook: &Value, key: &str| js_string(hook.get(key)).into_owned();
    let mut told: Vec<String> = kit
        .hook
        .hooks()
        .iter()
        .map(|hook| format!("{}: {}", text(hook, "type"), text(hook, "event")))
        .collect();
    told.sort();
    Ok(told)
}

#[tokio::test]
async fn requests_made_together_are_announced_once() -> Result<()> {
    let group = |kit: &Kit, status: i64| {
        let db = kit.scratch.db.clone();
        let lc = kit.lc.clone();
        async move {
            scratch::run(
                &db,
                &[
                    &format!(
                        r#"UPDATE "media_request" SET "status" = {status}, "requestGroup" = 'a'"#
                    ),
                    r#"UPDATE "media" SET "status" = 2 WHERE "id" = 1"#,
                ],
            )
            .await?;
            let mut group = Vec::new();
            for id in [1, 2] {
                group.extend(lc.load(id).await?);
            }
            lc.after_insert(&mut group).await;
            anyhow::Ok(())
        }
    };
    let kit = Kit::new("lifecycle-group-pending").await?;
    kit.request(1, 1, false, &[]).await?;
    kit.request(2, 1, true, &[]).await?;
    group(&kit, PENDING).await?;
    assert_eq!(
        told(&kit, 1).await?,
        ["MEDIA_PENDING: New Movie Request (Standard + Dub)",],
        "one press, told once"
    );

    // Approved at once, and what becomes of each copy is told on its own.
    let kit = Kit::new("lifecycle-group-approved").await?;
    kit.request(1, 1, false, &[]).await?;
    kit.request(2, 1, true, &[]).await?;
    kit.original.set_titles(Vec::new());
    kit.dub.fail("/movie");
    group(&kit, APPROVED).await?;
    assert_eq!(
        told(&kit, 2).await?,
        [
            "MEDIA_AUTO_APPROVED: Movie Request Automatically Approved (Standard + Dub)",
            "MEDIA_FAILED: Movie Request Failed (Dub)",
        ],
        "only the dub failed"
    );
    assert_eq!(kit.original.writes(), ["POST /movie"], "sent once");
    scratch::run(
        &kit.scratch.db,
        &[r#"UPDATE "media" SET "status" = 5 WHERE "id" = 1"#],
    )
    .await?;
    kit.decide(1, COMPLETED).await?;
    let all = told(&kit, 3).await?;
    assert_eq!(
        all.get(1).map(String::as_str),
        Some("MEDIA_AVAILABLE: Movie Request Now Available"),
        "the standard copy arrived: {all:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_version_already_there_is_told_apart_from_the_rest() -> Result<()> {
    let kit = Kit::new("lifecycle-group-there").await?;
    // The original (media 2) is available with both seasons.
    kit.request(1, 2, false, &[1]).await?;
    kit.request(2, 2, true, &[1, 2]).await?;
    let mut group = Vec::new();
    for id in [1, 2] {
        let mut e = kit.lc.load(id).await?.context("the request")?;
        e.row.status = APPROVED;
        group.push(e);
    }
    kit.lc.save_all(&mut group).await?;
    let all = told(&kit, 2).await?;
    assert!(
        all.contains(&String::from(
            "MEDIA_APPROVED: Series Request Approved (Dub)"
        )),
        "only the dub is on its way: {all:?}"
    );
    assert!(
        all.contains(&String::from("MEDIA_AVAILABLE: Series Now Available")),
        "the original is there: {all:?}"
    );
    Ok(())
}

/// Delete the dub's servers as the settings do, closing their requests.
async fn delete_dub(kit: &Kit) -> Result<()> {
    let _guard = REQUEST_LOCK.lock().await;
    for kind in ["movie", "tv"] {
        serviceslot::retire(&kit.scratch.db, kind, 1).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_dub_closed_while_it_is_sent_stays_closed() -> Result<()> {
    // The server answers what is asked before the add, or the add's own
    // first question, only once it is deleted: well, or with an error.
    let calls = [
        (1, "/tag"),
        (2, "/tag"),
        (1, "/movie/lookup"),
        (2, "/series/lookup"),
    ];
    for (index, (media, held)) in calls.into_iter().enumerate() {
        for fails in [true, false] {
            // Once an add has begun it can't be taken back.
            if held != "/tag" && !fails {
                continue;
            }
            let mut kit = Kit::new(&format!("lifecycle-closed-{index}-{fails}")).await?;
            let mut dub = kit.dub.entry(1, Some("Dub"));
            crate::settings::merge(&mut dub, json!({ "tagRequests": true }));
            let servers = json!([kit.original.entry(0, None), dub]);
            kit.lc.settings = Arc::new(Settings::from_file_value(
                json!({ "radarr": servers, "sonarr": servers, "notifications": notifications(&kit.hook) }),
                None,
            )?);
            let kit = kit;
            let db = &kit.scratch.db;
            let seasons: &[i64] = if media == 2 { &[1] } else { &[] };
            kit.request(1, media, true, seasons).await?;
            let gate = kit.dub.hold(held);
            let case = format!("media {media}, {held}, fails: {fails}");
            let close = async {
                eventually(held, || async { Ok(kit.dub.holding()) }).await?;
                delete_dub(&kit).await?;
                if fails {
                    kit.dub.fail("/");
                }
                gate.add_permits(1);
                anyhow::Ok(())
            };
            let (decided, closed) = tokio::join!(kit.decide(1, APPROVED), close);
            decided?;
            closed?;
            // Time for what runs in the background.
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            assert_eq!(ints(db, REQUESTS).await?, [DECLINED], "{case}");
            let left = r#"SELECT "status" FROM "season_request""#;
            assert_eq!(
                ints(db, left).await?,
                vec![DECLINED; seasons.len()],
                "{case}"
            );
            assert!(service_rows(db).await?.is_empty(), "nothing waits: {case}");
            let written = kit.dub.writes();
            let added = written.iter().any(|w| w != "POST /tag");
            assert!(!added, "{case}: {written:?}");
            let failed = kit
                .hook
                .hooks()
                .iter()
                .any(|h| js_string(h.get("type")) == "MEDIA_FAILED");
            assert!(!failed, "nobody is told it failed: {case}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_dub_closed_before_its_turn_isnt_sent() -> Result<()> {
    for media in [1, 2] {
        let kit = Kit::new(&format!("lifecycle-closed-turn-{media}")).await?;
        let db = &kit.scratch.db;
        let seasons: &[i64] = if media == 2 { &[1] } else { &[] };
        kit.request(1, media, true, seasons).await?;
        // Approved at once; the hooks reach it after its server is deleted.
        scratch::run(db, &[r#"UPDATE "media_request" SET "status" = 2"#]).await?;
        let mut e = kit.lc.load(1).await?.context("the request")?;
        delete_dub(&kit).await?;
        kit.lc.after_insert(std::slice::from_mut(&mut e)).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(kit.dub.calls().is_empty(), "not even asked: media {media}");
        assert_eq!(ints(db, REQUESTS).await?, [DECLINED], "media {media}");
        assert_eq!(e.row.status, DECLINED, "and answered so: media {media}");
        assert!(service_rows(db).await?.is_empty(), "nothing waits for it");
    }
    Ok(())
}

#[tokio::test]
async fn a_deferred_movie_send_cannot_restore_a_removed_copy() -> Result<()> {
    let kit = Kit::new("lifecycle-removed-movie").await?;
    let db = &kit.scratch.db;
    kit.request(1, 1, true, &[]).await?;
    let guard = serviceslot::write_guard("movie", 1).await;
    kit.decide(1, APPROVED).await?;
    assert!(kit.lc.state.sends.delivering(1));
    db.execute(
        r#"UPDATE "media_request" SET "status" = 5 WHERE "id" = 1"#,
        &[],
    )
    .await?;
    drop(guard);
    eventually("send stopped", || async {
        Ok(!kit.lc.state.sends.delivering(1))
    })
    .await?;
    assert!(kit.dub.writes().is_empty());
    assert_eq!(ints(db, REQUESTS).await?, [COMPLETED]);
    Ok(())
}
