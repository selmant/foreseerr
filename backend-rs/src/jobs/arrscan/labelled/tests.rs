//! Whole scans of a default server (0) and a labelled one (1) on this
//! machine, over a scratch database.

use super::*;

use std::sync::Arc;

use serde_json::json;

use crate::dbtx::scratch::{self, ints, Scratch};
use crate::fakearr::{default_copies, eventually, notifications, service_rows, FakeArr};
use crate::jobs::arrscan::{run_radarr, run_sonarr};
use crate::jobs::scanbase::ARR_SCANS;
use crate::jobs::JobCtx;
use crate::lifecycle::DECLINED;
use crate::settings::Settings;

const REQUESTS: &str = r#"SELECT "status" FROM "media_request" ORDER BY "id""#;

/// TMDB ids of these tests alone: the answers are cached for the process.
const FILM: i64 = 9_920_001;
const OTHER_FILM: i64 = 9_920_002;
const DUB_ONLY_FILM: i64 = 9_920_003;
const SHOW: i64 = 9_920_011;
const DUB_ONLY_SHOW: i64 = 9_920_012;
/// What TVDB calls the shows.
const TVDB: i64 = 9_920_111;
const DUB_ONLY_TVDB: i64 = 9_920_112;

struct Kit {
    scratch: Scratch,
    original: FakeArr,
    dub: FakeArr,
    hook: FakeArr,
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

fn movie(id: i64, tmdb_id: i64, has_file: bool, monitored: bool) -> Value {
    json!({
        "id": id, "tmdbId": tmdb_id, "title": format!("Film {tmdb_id}"),
        "titleSlug": format!("film-{tmdb_id}"), "hasFile": has_file, "monitored": monitored,
    })
}

/// A series whose seasons, from 1 on, have this many of their ten episodes
/// and are monitored or not.
fn series(id: i64, tvdb_id: i64, seasons: &[(i64, bool)]) -> Value {
    let seasons: Vec<Value> = (1..)
        .zip(seasons)
        .map(|(number, (files, monitored)): (i64, _)| {
            json!({
                "seasonNumber": number, "monitored": monitored,
                "statistics": { "episodeFileCount": files, "totalEpisodeCount": 10 },
            })
        })
        .collect();
    json!({
        "id": id, "tvdbId": tvdb_id, "title": "Show", "titleSlug": "show",
        "monitored": true, "seasons": seasons,
    })
}

fn remember_titles() {
    for id in [FILM, OTHER_FILM, DUB_ONLY_FILM] {
        crate::tmdb::remember_title_for_tests(
            "movie",
            id,
            "en",
            json!({ "id": id, "title": "Film", "release_date": "1999-10-15" }),
        );
    }
    for (id, tvdb) in [(SHOW, TVDB), (DUB_ONLY_SHOW, DUB_ONLY_TVDB)] {
        let mut seasons: Vec<Value> = (1..=4)
            .map(|n| {
                json!({
                    "season_number": n, "episode_count": 10,
                    "air_date": format!("{}-04-17", 2010 + n),
                })
            })
            .collect();
        // One more to come, of the show whose original is there.
        if id == SHOW {
            seasons
                .push(json!({ "season_number": 5, "episode_count": 10, "air_date": "2999-04-17" }));
        }
        let show = json!({
            "id": id, "name": "Show", "first_air_date": "2011-04-17",
            "external_ids": { "tvdb_id": tvdb }, "seasons": seasons,
        });
        crate::tmdb::remember_title_for_tests("tv", id, "en", show.clone());
        crate::tmdb::remember_scan_for_tests(
            &format!("/tv/{id}"),
            &[
                ("language", "en"),
                ("append_to_response", "keywords,external_ids"),
            ],
            show,
        );
        crate::tmdb::remember_scan_for_tests(
            &format!("/find/{tvdb}"),
            &[("external_source", "tvdb_id"), ("language", "en")],
            json!({ "tv_results": [{ "id": id }] }),
        );
    }
}

impl Kit {
    /// The film (media 1) and the show's first two seasons (media 3) are
    /// there in the original; the other film (media 2) is processing.
    async fn new(tag: &str) -> Result<Self> {
        remember_titles();
        let scratch = scratch::sqlite(tag).await?;
        let seed = [
            String::from(
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (1, 'owner@example.test', '', 2)"#,
            ),
            format!(
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "tvdbId", "status", "serviceId", "externalServiceId", "externalServiceSlug", "jellyfinMediaId", "updatedAt") VALUES
                    (1, 'movie', {FILM}, NULL, 5, 0, 11, 'film-{FILM}', 'jf-film', '2020-01-01 00:00:00'),
                    (2, 'movie', {OTHER_FILM}, NULL, 3, 0, 12, 'film-{OTHER_FILM}', NULL, '2020-01-01 00:00:00'),
                    (3, 'tv', {SHOW}, {TVDB}, 4, 0, 13, 'show', 'jf-show', '2020-01-01 00:00:00')"#
            ),
            String::from(
                r#"INSERT INTO "season" ("seasonNumber", "status", "mediaId", "updatedAt") VALUES
                    (1, 5, 3, '2020-01-01 00:00:00'), (2, 5, 3, '2020-01-01 00:00:00'),
                    (3, 1, 3, '2020-01-01 00:00:00'), (4, 1, 3, '2020-01-01 00:00:00'),
                    (5, 1, 3, '2020-01-01 00:00:00')"#,
            ),
        ];
        for sql in &seed {
            scratch.db.execute(sql, &[]).await?;
        }
        let original = FakeArr::start(vec![
            movie(11, FILM, true, true),
            movie(12, OTHER_FILM, false, true),
            series(13, TVDB, &[(10, true), (10, true)]),
        ])
        .await?;
        let dub = FakeArr::start(Vec::new()).await?;
        let hook = FakeArr::start(Vec::new()).await?;
        let servers = json!([original.entry(0, None), dub.entry(1, Some("Dub"))]);
        let settings = json!({
            "radarr": servers, "sonarr": servers, "notifications": notifications(&hook),
        });
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-{tag}-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        let kit = Self {
            scratch,
            original,
            dub,
            hook,
            settings,
            dir,
        };
        kit.save_settings()?;
        Ok(kit)
    }

    fn save_settings(&self) -> Result<()> {
        std::fs::write(self.dir.join("settings.json"), self.settings.to_string())?;
        Ok(())
    }

    fn job(&self) -> Result<JobCtx> {
        let state = crate::state::AppState::for_tests(self.scratch.db.clone(), &self.dir)?;
        let settings = Settings::from_file_value(self.settings.clone(), None)?;
        Ok(JobCtx::new(Arc::new(state), Arc::new(settings)))
    }

    async fn scan_movies(&self) -> Result<()> {
        let _alone = ARR_SCANS.lock().await;
        run_radarr(&self.job()?).await
    }

    async fn scan_series(&self) -> Result<()> {
        let _alone = ARR_SCANS.lock().await;
        run_sonarr(&self.job()?).await
    }

    /// Scan the movies, doing `during` between the labelled server's list
    /// being asked for and its arrival.
    async fn scan_movies_while<F>(&self, during: F) -> Result<()>
    where
        F: AsyncFnOnce(&JobCtx) -> Result<()>,
    {
        let _alone = ARR_SCANS.lock().await;
        let gate = self.dub.hold_list();
        self.dub.clear();
        let job = self.job()?;
        let run = {
            let job = job.clone();
            tokio::spawn(async move { run_radarr(&job).await })
        };
        eventually("the labelled server's list", || async {
            Ok(!self.dub.calls().is_empty())
        })
        .await?;
        during(&job).await?;
        gate.add_permits(1);
        run.await?
    }

    /// A request by user 1 for `media_id`, its seasons approved if it is.
    async fn request(
        &self,
        id: i64,
        media_id: i64,
        service: bool,
        status: i64,
        seasons: &[i64],
    ) -> Result<()> {
        let kind = if media_id == 3 { "tv" } else { "movie" };
        let server = i64::from(service);
        let db = &self.scratch.db;
        db.execute(
            &format!(r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "isServiceRequest", "serverId") VALUES ({id}, {status}, '{kind}', {media_id}, 1, {service}, {server})"#),
            &[],
        )
        .await?;
        for season in seasons {
            db.execute(
                &format!(r#"INSERT INTO "season_request" ("seasonNumber", "status", "requestId") VALUES ({season}, {}, {id})"#, status.min(APPROVED)),
                &[],
            )
            .await?;
        }
        Ok(())
    }

    /// Set the labelled server's status row of a title.
    async fn row(&self, media_id: i64, status: i64, seasons: Option<&str>) -> Result<()> {
        let seasons = seasons.map_or_else(|| String::from("NULL"), |s| format!("'{s}'"));
        self.scratch
            .db
            .execute(
                &format!(r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status", "seasonStatuses") VALUES ({media_id}, 1, {status}, {seasons}) ON CONFLICT ("mediaId", "serviceId") DO UPDATE SET "status" = excluded."status", "seasonStatuses" = excluded."seasonStatuses""#),
                &[],
            )
            .await?;
        Ok(())
    }

    /// The requests, the status rows and the season requests as they are.
    async fn state(&self) -> Result<(Vec<i64>, Vec<String>)> {
        let db = &self.scratch.db;
        Ok((ints(db, REQUESTS).await?, service_rows(db).await?))
    }

    async fn event(&self, event: &str) -> Result<()> {
        eventually(event, || async {
            Ok(self
                .hook
                .hooks()
                .iter()
                .any(|h| h.get("event").and_then(Value::as_str) == Some(event)))
        })
        .await
    }
}

#[tokio::test]
async fn each_copy_arriving_answers_its_own_requests() -> Result<()> {
    let kit = Kit::new("labelled-arrival").await?;
    let db = &kit.scratch.db;
    kit.request(1, 2, false, APPROVED, &[]).await?;
    kit.request(2, 2, true, APPROVED, &[]).await?;
    kit.request(3, 1, true, PENDING, &[]).await?;
    kit.dub.set_titles(vec![
        movie(21, FILM, true, true),
        movie(22, OTHER_FILM, true, true),
    ]);
    let before = default_copies(db).await?;
    kit.scan_movies().await?;
    assert_eq!(
        kit.state().await?,
        (
            vec![APPROVED, COMPLETED, COMPLETED],
            vec![String::from("1:1=5"), String::from("2:1=5")]
        ),
        "the dubs came in; the original of the second is still awaited"
    );
    assert_eq!(
        default_copies(db).await?,
        before,
        "the originals are untouched"
    );
    assert_eq!(
        ints(
            db,
            r#"SELECT "externalServiceId" FROM "media_service_status" ORDER BY "mediaId""#
        )
        .await?,
        [21, 22],
        "with the ids the labelled server gave them"
    );
    kit.event("Movie Request Now Available (Dub)").await?;

    // The other way round.
    scratch::run(
        db,
        &[r#"UPDATE "media_request" SET "status" = 2 WHERE "id" = 2"#],
    )
    .await?;
    kit.original.set_titles(vec![
        movie(11, FILM, true, true),
        movie(12, OTHER_FILM, true, true),
    ]);
    kit.dub.set_titles(vec![
        movie(21, FILM, true, true),
        movie(22, OTHER_FILM, false, true),
    ]);
    kit.scan_movies().await?;
    assert_eq!(
        kit.state().await?,
        (
            vec![COMPLETED, APPROVED, COMPLETED],
            vec![String::from("1:1=5"), String::from("2:1=3")]
        ),
        "only the original's; the dub lost its file and is wanted again"
    );
    assert_eq!(
        ints(db, r#"SELECT "status" FROM "media" WHERE "id" = 2"#).await?,
        [5],
        "the original is available"
    );
    Ok(())
}

#[tokio::test]
async fn titles_only_dubbed_stay_unknown_elsewhere() -> Result<()> {
    let kit = Kit::new("labelled-only").await?;
    let db = &kit.scratch.db;
    let before = default_copies(db).await?;
    kit.dub.set_titles(vec![
        movie(21, DUB_ONLY_FILM, true, true),
        // Neither there nor wanted: not worth a row.
        movie(22, 9_920_009, false, false),
        movie(23, FILM, false, false),
        series(31, DUB_ONLY_TVDB, &[(10, true), (3, true), (0, true)]),
    ]);
    kit.scan_movies().await?;
    kit.dub.set_titles(vec![series(
        31,
        DUB_ONLY_TVDB,
        &[(10, true), (3, true), (0, true)],
    )]);
    kit.scan_series().await?;
    assert_eq!(
        service_rows(db).await?,
        [
            String::from("4:1=5"),
            String::from(r#"5:1=4 {"1":5,"2":4,"3":3,"4":1}"#)
        ],
        "their own statuses"
    );
    assert_eq!(
        ints(
            db,
            r#"SELECT COUNT(*) FROM "media" WHERE "id" > 3 AND "status" = 1 AND "status4k" = 1 AND "serviceId" IS NULL AND "externalServiceId" IS NULL AND "jellyfinMediaId" IS NULL"#
        )
        .await?,
        [2],
        "nothing says the original is there"
    );
    assert!(
        ints(db, r#"SELECT "id" FROM "season" WHERE "mediaId" > 3"#)
            .await?
            .is_empty(),
        "nor any season of it"
    );
    scratch::run(db, &[r#"DELETE FROM "media" WHERE "id" > 3"#]).await?;
    assert_eq!(
        default_copies(db).await?,
        before,
        "the others are untouched"
    );
    Ok(())
}

#[tokio::test]
async fn a_removed_dub_closes_its_own_requests_once() -> Result<()> {
    let kit = Kit::new("labelled-removed").await?;
    let db = &kit.scratch.db;
    kit.row(1, 5, None).await?;
    // Approved without a row: the server went down before it was written.
    kit.request(1, 2, false, APPROVED, &[]).await?;
    kit.request(2, 2, true, APPROVED, &[]).await?;
    kit.request(3, 1, true, APPROVED, &[]).await?;
    kit.request(4, 1, true, FAILED, &[]).await?;
    kit.dub
        .set_titles(vec![movie(29, DUB_ONLY_FILM, false, false)]);
    let before = default_copies(db).await?;
    kit.scan_movies().await?;
    let after = (
        vec![APPROVED, DECLINED, DECLINED, FAILED],
        vec![String::from("1:1=7")],
    );
    assert_eq!(
        kit.state().await?,
        after,
        "deleted, and only the approved requests for it are declined"
    );
    kit.dub.clear();
    kit.scan_movies().await?;
    assert_eq!(kit.state().await?, after, "a second scan changes nothing");
    assert_eq!(kit.dub.calls().len(), 1, "nor does it ask about it again");
    assert_eq!(
        default_copies(db).await?,
        before,
        "the originals are untouched"
    );
    Ok(())
}

#[tokio::test]
async fn an_unsure_list_changes_nothing() -> Result<()> {
    let kit = Kit::new("labelled-unsure").await?;
    let db = &kit.scratch.db;
    kit.row(1, 5, None).await?;
    kit.row(2, 3, None).await?;
    kit.request(1, 2, true, APPROVED, &[]).await?;
    let before = (default_copies(db).await?, kit.state().await?);
    let unchanged =
        || async { Ok::<_, anyhow::Error>((default_copies(db).await?, kit.state().await?)) };

    kit.scan_movies().await?;
    assert_eq!(unchanged().await?, before, "an empty list");

    kit.dub.set_titles(vec![movie(29, 9_920_009, false, false)]);
    kit.dub.fail("/movie");
    kit.scan_movies().await?;
    assert_eq!(unchanged().await?, before, "no list");

    kit.dub.recover();
    kit.dub.fail("/movie?tmdbId");
    kit.scan_movies().await?;
    assert_eq!(
        unchanged().await?,
        before,
        "a title that can't be confirmed"
    );

    kit.dub.recover();
    kit.scan_movies_while(async |job| {
        job.cancel();
        Ok(())
    })
    .await?;
    assert_eq!(unchanged().await?, before, "a cancelled run");

    kit.scan_movies().await?;
    assert_eq!(
        kit.state().await?,
        (
            vec![DECLINED],
            vec![String::from("1:1=7"), String::from("2:1=1")]
        ),
        "a good one does"
    );
    Ok(())
}

#[tokio::test]
async fn a_delivery_pending_before_the_scan_survives_cleanup() -> Result<()> {
    let kit = Kit::new("labelled-delivery").await?;
    kit.request(1, 1, true, APPROVED, &[]).await?;
    kit.row(1, 3, None).await?;
    kit.dub
        .set_titles(vec![movie(22, OTHER_FILM, false, false)]);
    let job = kit.job()?;
    let delivery = job.state.sends.delivery(1);
    let _alone = ARR_SCANS.lock().await;
    run_radarr(&job).await?;
    assert_eq!(kit.state().await?.0, [APPROVED]);
    drop(delivery);
    assert!(!job.state.sends.delivering(1));
    run_radarr(&kit.job()?).await?;
    assert_eq!(kit.state().await?.0, [DECLINED]);
    Ok(())
}

#[tokio::test]
async fn an_approval_during_the_scan_is_left_alone() -> Result<()> {
    let kit = Kit::new("labelled-during").await?;
    let db = &kit.scratch.db;
    kit.request(1, 1, true, PENDING, &[]).await?;
    kit.request(2, 2, true, PENDING, &[]).await?;
    // The first isn't there, the second not wanted: true when listed.
    kit.dub
        .set_titles(vec![movie(22, OTHER_FILM, false, false)]);
    let before = default_copies(db).await?;
    kit.scan_movies_while(async |_| {
        scratch::run(db, &[r#"UPDATE "media_request" SET "status" = 2"#]).await?;
        kit.row(1, 3, None).await?;
        kit.row(2, 3, None).await
    })
    .await?;
    let waiting = (
        vec![APPROVED, APPROVED],
        vec![String::from("1:1=3"), String::from("2:1=3")],
    );
    assert_eq!(kit.state().await?, waiting, "both are on their way");

    // Approved just before, and there by the time it is asked about.
    kit.scan_movies_while(async |_| {
        kit.dub.set_titles(vec![
            movie(21, FILM, false, true),
            movie(22, OTHER_FILM, false, true),
        ]);
        Ok(())
    })
    .await?;
    assert_eq!(kit.state().await?, waiting, "the list was already old");
    assert_eq!(
        default_copies(db).await?,
        before,
        "the originals are untouched"
    );
    Ok(())
}

#[tokio::test]
async fn an_unmonitored_dub_is_given_up() -> Result<()> {
    let kit = Kit::new("labelled-unmonitored").await?;
    let db = &kit.scratch.db;
    kit.row(1, 3, None).await?;
    kit.row(2, 3, None).await?;
    kit.request(1, 1, true, APPROVED, &[]).await?;
    kit.request(2, 2, true, APPROVED, &[]).await?;
    kit.request(3, 2, false, APPROVED, &[]).await?;
    kit.dub.set_titles(vec![
        movie(21, FILM, false, false),
        movie(22, OTHER_FILM, false, true),
    ]);
    let before = default_copies(db).await?;
    kit.scan_movies().await?;
    assert_eq!(
        kit.state().await?,
        (
            vec![DECLINED, APPROVED, APPROVED],
            vec![String::from("1:1=1"), String::from("2:1=3")]
        ),
        "only the one nobody looks for any more"
    );
    kit.event("Movie Request Declined (Dub)").await?;
    assert_eq!(
        default_copies(db).await?,
        before,
        "the originals are untouched"
    );
    Ok(())
}

#[tokio::test]
async fn named_series_waits_for_its_first_listing() -> Result<()> {
    let kit = Kit::new("labelled-first-list").await?;
    kit.row(3, PROCESSING, Some(r#"{"1":3,"5":3}"#)).await?;
    kit.request(1, 3, true, APPROVED, &[1]).await?;
    kit.request(2, 3, true, APPROVED, &[5]).await?;
    let mut show = series(31, TVDB, &[]);
    kit.dub.set_titles(vec![show.clone()]);
    kit.scan_series().await?;
    assert_eq!(
        kit.state().await?,
        (
            vec![APPROVED, APPROVED],
            vec![String::from(r#"3:1=3 {"1":3,"2":1,"3":1,"4":1,"5":3}"#)]
        ),
        "only requested seasons wait, regardless of TMDB dates"
    );
    show.as_object_mut()
        .ok_or_else(|| anyhow!("series"))?
        .insert(String::from("monitored"), Value::Bool(false));
    kit.dub.set_titles(vec![show]);
    kit.scan_series().await?;
    assert_eq!(
        ints(&kit.scratch.db, REQUESTS).await?,
        [DECLINED, DECLINED],
        "unmonitoring the series stops waiting even for a future season"
    );
    Ok(())
}

#[tokio::test]
async fn seasons_arrive_and_are_given_up_one_by_one() -> Result<()> {
    let kit = Kit::new("labelled-seasons").await?;
    let db = &kit.scratch.db;
    kit.row(3, 3, Some(r#"{"1":3,"2":3,"3":3,"4":3,"5":3}"#))
        .await?;
    kit.request(1, 3, true, APPROVED, &[1, 2, 3]).await?;
    kit.request(2, 3, true, APPROVED, &[2]).await?;
    kit.request(3, 3, true, APPROVED, &[4]).await?;
    kit.request(4, 3, true, PENDING, &[1, 3]).await?;
    kit.request(5, 3, false, APPROVED, &[3]).await?;
    kit.request(6, 3, true, APPROVED, &[5]).await?;
    // Season 1 is there, 2 no longer monitored and 3 awaited. Sonarr lists
    // neither 4 nor 5. Season 4 aired years ago, so it isn't coming and
    // waiting for it would keep its request open forever; it used to wait
    // like 5, which TMDB says is still to air and Sonarr may yet list.
    kit.dub
        .set_titles(vec![series(31, TVDB, &[(10, true), (0, false), (0, true)])]);
    let before = default_copies(db).await?;
    kit.scan_series().await?;
    assert_eq!(
        kit.state().await?,
        (
            vec![APPROVED, DECLINED, DECLINED, PENDING, APPROVED, APPROVED],
            vec![String::from(r#"3:1=4 {"1":5,"2":1,"3":3,"4":1,"5":3}"#)]
        ),
        "seasons 2 and 4 are all the second and third requests asked for"
    );
    let seasons = r#"SELECT "requestId" * 100 + "seasonNumber" * 10 + "status" FROM "season_request" ORDER BY 1"#;
    assert_eq!(
        ints(db, seasons).await?,
        [115, 132, 223, 343, 411, 431, 532, 652],
        "the first got season 1, lost season 2 and waits for season 3"
    );
    assert_eq!(
        default_copies(db).await?,
        before,
        "the original is untouched"
    );

    kit.dub.set_titles(vec![series(
        31,
        TVDB,
        &[(10, true), (0, false), (10, true)],
    )]);
    kit.scan_series().await?;
    assert_eq!(
        kit.state().await?,
        (
            vec![COMPLETED, DECLINED, DECLINED, COMPLETED, APPROVED, APPROVED],
            vec![String::from(r#"3:1=4 {"1":5,"2":1,"3":5,"4":1,"5":3}"#)]
        ),
        "everything they still asked for is there"
    );
    kit.event("Series Request Now Available (Dub)").await?;
    assert_eq!(
        default_copies(db).await?,
        before,
        "the original is untouched"
    );

    kit.dub
        .set_titles(vec![series(32, DUB_ONLY_TVDB, &[(10, true)])]);
    kit.scan_series().await?;
    assert_eq!(
        ints(db, REQUESTS).await?,
        [COMPLETED, DECLINED, DECLINED, COMPLETED, APPROVED, DECLINED],
        "the series is gone, and so is what it was awaited for"
    );
    assert_eq!(
        service_rows(db).await?.first().map(String::as_str),
        Some("3:1=7"),
        "deleted"
    );
    Ok(())
}

#[tokio::test]
async fn a_season_that_came_in_stays_answered() -> Result<()> {
    let kit = Kit::new("labelled-answered").await?;
    let db = &kit.scratch.db;
    let before = default_copies(db).await?;
    kit.row(3, 3, Some(r#"{"1":3,"2":3,"3":3}"#)).await?;
    kit.request(1, 3, true, APPROVED, &[1, 2]).await?;
    kit.request(2, 3, true, APPROVED, &[1, 3]).await?;
    let seasons = r#"SELECT "requestId" * 100 + "seasonNumber" * 10 + "status" FROM "season_request" ORDER BY 1"#;
    kit.dub
        .set_titles(vec![series(31, TVDB, &[(10, true), (0, true), (0, true)])]);
    kit.scan_series().await?;
    assert_eq!(
        ints(db, seasons).await?,
        [115, 122, 215, 232],
        "season 1 came in"
    );

    // Season 1 goes again, and 2 comes in.
    kit.dub
        .set_titles(vec![series(31, TVDB, &[(0, false), (10, true), (0, true)])]);
    kit.scan_series().await?;
    assert_eq!(
        ints(db, REQUESTS).await?,
        [COMPLETED, APPROVED],
        "the first request got all it asked for, the second waits for season 3"
    );

    // Nothing is left, and 3 is given up.
    kit.dub.set_titles(vec![series(
        31,
        TVDB,
        &[(0, false), (0, false), (0, false)],
    )]);
    kit.scan_series().await?;
    assert_eq!(
        kit.state().await?,
        (
            vec![COMPLETED, COMPLETED],
            vec![String::from(r#"3:1=1 {"1":1,"2":1,"3":1,"4":1,"5":1}"#)]
        ),
        "the second got what there was, so it isn't declined"
    );
    assert_eq!(
        ints(db, seasons).await?,
        [115, 125, 215],
        "without the season nobody looks for"
    );
    assert_eq!(
        default_copies(db).await?,
        before,
        "the original is untouched"
    );
    Ok(())
}

#[tokio::test]
async fn a_series_that_is_gone_keeps_what_came_in_answered() -> Result<()> {
    let kit = Kit::new("labelled-gone").await?;
    let db = &kit.scratch.db;
    let before = default_copies(db).await?;
    kit.row(3, 4, Some(r#"{"1":5,"2":3,"3":3}"#)).await?;
    kit.request(1, 3, true, APPROVED, &[1, 2]).await?;
    kit.request(2, 3, true, APPROVED, &[2, 3]).await?;
    kit.request(3, 3, true, APPROVED, &[1, 2, 3]).await?;
    kit.request(4, 3, true, PENDING, &[2]).await?;
    kit.request(5, 3, false, APPROVED, &[3]).await?;
    scratch::run(
        db,
        &[
            r#"UPDATE "season_request" SET "status" = 5 WHERE "seasonNumber" = 1"#,
            // Season 3 failed: it doesn't keep a request open either.
            r#"UPDATE "season_request" SET "status" = 4 WHERE "requestId" = 3 AND "seasonNumber" = 3"#,
        ],
    )
    .await?;
    kit.dub
        .set_titles(vec![series(32, DUB_ONLY_TVDB, &[(10, true)])]);
    kit.scan_series().await?;
    assert_eq!(
        ints(db, REQUESTS).await?,
        [COMPLETED, DECLINED, COMPLETED, PENDING, APPROVED],
        "season 1 came in for the first and third; the second got nothing"
    );
    assert_eq!(
        ints(
            db,
            r#"SELECT "requestId" * 100 + "seasonNumber" * 10 + "status" FROM "season_request" WHERE "requestId" IN (1, 3) ORDER BY 1"#
        )
        .await?,
        [115, 315, 334],
        "without the season that never came"
    );
    assert_eq!(
        ints(
            db,
            r#"SELECT "tvQuotaUnits" FROM "media_request" WHERE "id" = 1"#
        )
        .await?,
        [1],
        "which doesn't count any more"
    );
    assert_eq!(
        service_rows(db).await?.first().map(String::as_str),
        Some("3:1=7"),
        "deleted"
    );
    // The scan found the other show for itself.
    scratch::run(db, &[r#"DELETE FROM "media" WHERE "id" > 3"#]).await?;
    assert_eq!(
        default_copies(db).await?,
        before,
        "the original is untouched"
    );
    Ok(())
}

/// A dataset that says which TVDB season holds which of `tmdb_id`'s.
async fn map_seasons(kit: &Kit, tmdb_id: i64, tvdb: i64, seasons: &[(i64, i64)]) -> Result<()> {
    let db = &kit.scratch.db;
    db.execute(
        r#"INSERT INTO "mapping_dataset" ("key", "enabled", "generation") VALUES ('anibridge', true, 1) ON CONFLICT ("key") DO UPDATE SET "enabled" = true, "generation" = 1"#,
        &[],
    )
    .await?;
    let edges: Vec<crate::mappingpacks::EdgeRow> = seasons
        .iter()
        .map(|(from, to)| crate::mappingpacks::EdgeRow {
            src_ns: String::from("tmdb_show"),
            src_id: tmdb_id.to_string(),
            src_scope: format!("s{from}"),
            dst_ns: String::from("tvdb_show"),
            dst_id: tvdb.to_string(),
            dst_scope: format!("s{to}"),
            src_range: Some(String::from("1-10")),
            dst_range: Some(String::from("1-10")),
        })
        .collect();
    crate::mappingdatasets::write_generation(db, "anibridge", 1, &edges).await?;
    Ok(())
}

#[tokio::test]
async fn a_season_the_server_numbers_otherwise_is_still_awaited() -> Result<()> {
    let kit = Kit::new("labelled-mapped").await?;
    let db = &kit.scratch.db;
    let before = default_copies(db).await?;
    // What TMDB calls season 2 is season 1 on TVDB, and season 3 its
    // seasons 2 and 3.
    map_seasons(&kit, SHOW, TVDB, &[(2, 1), (3, 2), (3, 3)]).await?;
    kit.row(3, 3, Some(r#"{"2":3,"3":3,"4":3}"#)).await?;
    kit.request(1, 3, true, APPROVED, &[2]).await?;
    kit.request(2, 3, true, APPROVED, &[3]).await?;
    kit.request(3, 3, true, APPROVED, &[4]).await?;
    kit.dub.set_titles(vec![series(31, TVDB, &[(0, true)])]);
    kit.scan_series().await?;
    assert_eq!(
        ints(db, REQUESTS).await?,
        [APPROVED, DECLINED, DECLINED],
        "season 2 was sent as season 1, which is wanted; the others aren't listed"
    );

    // Partly there, then all of it.
    scratch::run(
        db,
        &[
            r#"UPDATE "media_request" SET "status" = 2 WHERE "id" = 2"#,
            r#"UPDATE "season_request" SET "status" = 2 WHERE "requestId" = 2"#,
        ],
    )
    .await?;
    kit.row(3, 3, Some(r#"{"2":3,"3":3}"#)).await?;
    kit.request(4, 3, true, PENDING, &[1]).await?;
    kit.dub
        .set_titles(vec![series(31, TVDB, &[(10, true), (10, true), (4, true)])]);
    kit.scan_series().await?;
    assert_eq!(
        kit.state().await?,
        (
            vec![COMPLETED, APPROVED, DECLINED, COMPLETED],
            vec![String::from(r#"3:1=4 {"1":5,"2":5,"3":4,"4":1,"5":1}"#)]
        ),
        "season 3 is only there once both of the server's seasons are"
    );
    kit.dub.set_titles(vec![series(
        31,
        TVDB,
        &[(10, true), (10, true), (10, true)],
    )]);
    kit.scan_series().await?;
    assert_eq!(
        ints(db, REQUESTS).await?,
        [COMPLETED, COMPLETED, DECLINED, COMPLETED],
        "both are"
    );
    assert_eq!(
        default_copies(db).await?,
        before,
        "the original is untouched"
    );
    Ok(())
}

#[tokio::test]
async fn a_renumbered_season_nobody_looks_for_is_given_up() -> Result<()> {
    let kit = Kit::new("labelled-mapped-off").await?;
    map_seasons(&kit, SHOW, TVDB, &[(2, 1)]).await?;
    kit.row(3, 3, Some(r#"{"2":3}"#)).await?;
    kit.request(1, 3, true, APPROVED, &[2]).await?;
    kit.dub
        .set_titles(vec![series(31, TVDB, &[(0, false), (0, true)])]);
    kit.scan_series().await?;
    assert_eq!(
        ints(&kit.scratch.db, REQUESTS).await?,
        [DECLINED],
        "its season 1 isn't wanted; that season 2 is says nothing"
    );
    Ok(())
}

#[tokio::test]
async fn a_season_missing_from_an_old_list_is_asked_about() -> Result<()> {
    let kit = Kit::new("labelled-relisted").await?;
    kit.row(3, 3, Some(r#"{"1":3,"4":3}"#)).await?;
    kit.request(1, 3, true, APPROVED, &[4]).await?;
    let old = series(31, TVDB, &[(10, true)]);
    let new = series(31, TVDB, &[(10, true), (0, false), (0, false), (0, true)]);
    kit.dub.set_titles(vec![old]);
    let gate = kit.dub.hold_list();
    kit.dub.clear();
    {
        let _alone = ARR_SCANS.lock().await;
        let job = kit.job()?;
        let run = tokio::spawn(async move { run_sonarr(&job).await });
        eventually("the labelled server's list", || async {
            Ok(!kit.dub.calls().is_empty())
        })
        .await?;
        kit.dub.set_titles(vec![new]);
        gate.add_permits(1);
        run.await??;
    }
    assert_eq!(
        kit.state().await?,
        (
            vec![APPROVED],
            vec![String::from(r#"3:1=4 {"1":5,"2":1,"3":1,"4":3,"5":1}"#)]
        ),
        "listed by now, so still awaited"
    );
    Ok(())
}

#[tokio::test]
async fn neither_server_waits_for_the_other() -> Result<()> {
    let mut kit = Kit::new("labelled-down").await?;
    kit.request(1, 2, false, APPROVED, &[]).await?;
    kit.request(2, 2, true, APPROVED, &[]).await?;
    kit.row(2, 3, None).await?;
    kit.row(1, 5, None).await?;
    // The labelled server is off, and the original of film 2 is gone.
    let up = kit.settings.clone();
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = closed.local_addr()?.port();
    drop(closed);
    if let Some(entry) = kit.settings.pointer_mut("/radarr/1/port") {
        *entry = json!(port);
    }
    kit.save_settings()?;
    kit.original.set_titles(vec![movie(11, FILM, true, true)]);
    kit.scan_movies().await?;
    let db = &kit.scratch.db;
    assert_eq!(
        kit.state().await?,
        (
            vec![DECLINED, APPROVED],
            vec![String::from("1:1=5"), String::from("2:1=3")]
        ),
        "the default scan and its cleanup finished; the dubs wait"
    );
    assert_eq!(
        ints(db, r#"SELECT "status" FROM "media" WHERE "id" = 2"#).await?,
        [UNKNOWN],
        "the original was given up"
    );

    let before = default_copies(db).await?;
    kit.settings = up;
    kit.save_settings()?;
    kit.original.fail("/movie");
    kit.dub.set_titles(vec![
        movie(21, FILM, true, true),
        movie(22, OTHER_FILM, true, true),
    ]);
    kit.scan_movies().await?;
    let db = &kit.scratch.db;
    assert_eq!(
        kit.state().await?,
        (
            vec![DECLINED, COMPLETED],
            vec![String::from("1:1=5"), String::from("2:1=5")]
        ),
        "with the default server off, the dubs still come in"
    );
    assert_eq!(
        default_copies(db).await?,
        before,
        "the originals are untouched"
    );
    Ok(())
}

#[tokio::test]
async fn a_silent_server_is_not_asked_about_every_title() -> Result<()> {
    let mut kit = Kit::new("labelled-silent").await?;
    for (id, media) in [(1, 1), (2, 2)] {
        kit.request(id, media, true, APPROVED, &[]).await?;
        kit.row(media, 3, None).await?;
    }
    // Neither film is in the list. The server never answers about the first
    // one, and would say that it doesn't have the second.
    let port = crate::jobs::availability_sync::tests::serve(vec![
        ("tmdbId=9920001", 0, ""),
        ("tmdbId=9920002", 200, "[]"),
        (
            "/api/v3/movie",
            200,
            r#"[{"id":23,"tmdbId":9920003,"title":"Film","titleSlug":"film","hasFile":true,"monitored":true}]"#,
        ),
    ])
    .await?;
    crate::settings::merge(
        &mut kit.settings,
        json!({"network": {"apiRequestTimeout": 1000}}),
    );
    if let Some(entry) = kit.settings.pointer_mut("/radarr/1/port") {
        *entry = json!(port);
    }
    kit.save_settings()?;
    kit.original.set_titles(vec![movie(11, FILM, true, true)]);
    kit.scan_movies().await?;
    assert_eq!(
        kit.state().await?,
        (
            vec![APPROVED, APPROVED],
            vec![
                String::from("1:1=3"),
                String::from("2:1=3"),
                String::from("4:1=5")
            ]
        ),
        "both wait for the next scan"
    );
    Ok(())
}

#[tokio::test]
async fn episodes_asked_of_the_default_server_keep_no_dub_waiting() -> Result<()> {
    // Sonarr 4 doesn't say which episodes it looks for, so there a season
    // with episode requests counts as wanted: of the copy they are for.
    let kit = Kit::new("labelled-episodes").await?;
    let db = &kit.scratch.db;
    kit.request(1, 3, true, APPROVED, &[3]).await?;
    kit.row(3, 3, Some(r#"{"1":5,"2":5,"3":3}"#)).await?;
    kit.request(2, 3, false, APPROVED, &[]).await?;
    scratch::run(
        db,
        &[
            r#"UPDATE "media_request" SET "episodeSelectionType" = 'watchAhead' WHERE "id" = 2"#,
            r#"INSERT INTO "episode_request" ("tvdbId", "seasonNumber", "episodeNumber", "status", "requestId") VALUES (1, 3, 1, 2, 2)"#,
        ],
    )
    .await?;
    let unwanted = [(10, true), (10, true), (0, false)];
    kit.original.set_titles(vec![series(13, TVDB, &unwanted)]);
    kit.dub.set_titles(vec![series(31, TVDB, &unwanted)]);
    kit.scan_series().await?;
    assert_eq!(
        ints(db, REQUESTS).await?,
        [DECLINED, APPROVED],
        "the dub of season 3 is given up, the episodes aren't"
    );
    Ok(())
}

#[tokio::test]
async fn a_server_deleted_during_its_scan_leaves_no_rows() -> Result<()> {
    let kit = Kit::new("labelled-retired").await?;
    let db = &kit.scratch.db;
    kit.row(1, 5, None).await?;
    kit.request(1, 2, true, APPROVED, &[]).await?;
    kit.dub.set_titles(vec![
        movie(21, FILM, true, true),
        movie(22, OTHER_FILM, true, true),
        movie(23, DUB_ONLY_FILM, true, true),
    ]);
    let before = default_copies(db).await?;
    kit.scan_movies_while(async |job| {
        job.state
            .settings
            .update(|settings| {
                settings["radarr"] = json!([kit.original.entry(0, None)]);
            })
            .await?;
        serviceslot::retire(db, "movie", 1).await
    })
    .await?;
    assert_eq!(
        kit.state().await?,
        (vec![DECLINED], Vec::new()),
        "as retiring it left them"
    );
    assert_eq!(default_copies(db).await?, before, "and no title was added");
    Ok(())
}

#[tokio::test]
async fn another_episode_order_is_asked_of_the_labelled_server() -> Result<()> {
    let kit = Kit::new("labelled-order").await?;
    let db = &kit.scratch.db;
    kit.row(3, 5, Some(r#"{"1":5}"#)).await?;
    let mut show = series(31, TVDB, &[(10, true)]);
    if let Some(show) = show.as_object_mut() {
        show.insert(String::from("seasonType"), json!("dvd"));
    }
    kit.dub.set_titles(vec![show]);
    // Failing here keeps the scan from going on to TVDB.
    kit.dub.fail("/episode");
    let before = (default_copies(db).await?, kit.state().await?);
    kit.scan_series().await?;
    let asked = |server: &FakeArr| -> Vec<String> {
        server
            .calls()
            .into_iter()
            .map(|(_, path, _)| path)
            .filter(|path| path.starts_with("/episode"))
            .collect()
    };
    assert_eq!(asked(&kit.dub), ["/episode?seriesId=31"], "its own series");
    assert!(asked(&kit.original).is_empty(), "never the default server");
    assert_eq!(
        (default_copies(db).await?, kit.state().await?),
        before,
        "a series that can't be read stays as it was"
    );
    Ok(())
}

#[test]
fn what_is_given_up_and_what_still_waits() {
    let stored = |seasons: &[(i64, i64)]| ServiceStatusRow {
        service_id: 1,
        status: PROCESSING,
        season_statuses: seasons.iter().copied().collect(),
        ..ServiceStatusRow::default()
    };
    let copy = |seasons: &[(i64, i64)], listed: &[i64]| Copy {
        tmdb_id: 1,
        tvdb_id: Some(2),
        row: ServiceStatusRow {
            status: UNKNOWN,
            ..stored(seasons)
        },
        listed: listed.iter().copied().collect(),
        awaiting_listing: false,
        unaired: HashSet::from([2]),
    };
    let request = |kind: &str, seasons: &[(i64, i64)]| RequestRow {
        request_type: kind.to_owned(),
        seasons: seasons
            .iter()
            .map(|&(season_number, status)| crate::db::SeasonRequestRow {
                season_number,
                status,
                ..crate::db::SeasonRequestRow::default()
            })
            .collect(),
        ..RequestRow::default()
    };
    let film = [request("movie", &[])];
    let gone = copy(&[], &[]);
    assert_eq!(given_up(Some(&stored(&[])), &gone, &[]), None, "no request");
    assert_eq!(
        given_up(Some(&stored(&[])), &gone, &film),
        Some(BTreeSet::new()),
        "a film nobody looks for"
    );
    assert!(given_up(None, &gone, &film).is_some(), "without a row too");
    let settled = ServiceStatusRow {
        status: UNKNOWN,
        ..stored(&[])
    };
    assert_eq!(given_up(Some(&settled), &gone, &film), None, "not awaited");

    let show = [request("tv", &[(1, APPROVED), (2, APPROVED), (3, FAILED)])];
    let waiting = stored(&[(1, PROCESSING), (2, PROCESSING), (3, PROCESSING)]);
    let mut now = copy(&[(1, UNKNOWN), (2, UNKNOWN), (3, UNKNOWN)], &[1, 3]);
    let partial = stored(&[(1, PARTIAL), (2, PROCESSING), (3, PROCESSING)]);
    assert_eq!(
        given_up(Some(&partial), &now, &show),
        Some(BTreeSet::from([1]))
    );
    let seasons = given_up(Some(&waiting), &now, &show);
    assert_eq!(
        seasons,
        Some(BTreeSet::from([1])),
        "season 2 is still to air, 3 had already failed"
    );
    keep_waiting(&mut now, Some(&waiting), &show, seasons.as_ref());
    assert_eq!(
        (now.row.status, now.row.season_statuses),
        (
            PROCESSING,
            [(1, UNKNOWN), (2, PROCESSING), (3, UNKNOWN)].into()
        ),
        "still waiting for season 2"
    );
    now = copy(&[(1, UNKNOWN), (3, UNKNOWN)], &[1, 3]);
    now.unaired.clear();
    assert_eq!(
        given_up(Some(&waiting), &now, &show),
        Some(BTreeSet::from([1, 2])),
        "aired and not listed, whether TMDB still lists it or not"
    );
    now.row.season_statuses.insert(2, PROCESSING);
    assert_eq!(
        given_up(Some(&waiting), &now, &show),
        Some(BTreeSet::from([1])),
        "pursued after all"
    );
}

#[test]
fn seasons_still_to_air() {
    // 2020-06-15, noon.
    let now = 1_592_222_400_000;
    let season = |number: i64, date: Value, episodes: i64| json!({ "season_number": number, "air_date": date, "episode_count": episodes });
    let show = json!({ "seasons": [
        season(1, json!("2020-06-14"), 10),
        season(2, json!("2020-06-15"), 10),
        season(3, json!("2020-06-16"), 0),
        season(4, Value::Null, 0),
        season(5, Value::Null, 10),
        season(6, json!(""), 0),
        { "season_number": 7 },
    ] });
    assert_eq!(
        unaired_seasons(&show, now),
        HashSet::from([2, 3, 4, 6]),
        "from today on, or only announced; without a word on it, not"
    );
    assert!(unaired_seasons(&json!({}), now).is_empty(), "no seasons");
}

#[test]
fn a_request_with_a_season_that_came_in_isnt_declined() {
    let request = |id: i64, seasons: &[(i64, i64)]| RequestRow {
        id,
        seasons: seasons
            .iter()
            .map(|&(season_number, status)| crate::db::SeasonRequestRow {
                id: id * 10 + season_number,
                season_number,
                status,
                ..crate::db::SeasonRequestRow::default()
            })
            .collect(),
        ..RequestRow::default()
    };
    let requests = [
        request(1, &[(1, COMPLETED), (2, APPROVED)]),
        request(2, &[(1, APPROVED), (3, APPROVED)]),
        request(3, &[(1, COMPLETED), (3, APPROVED)]),
        request(4, &[(1, COMPLETED), (4, FAILED)]),
    ];
    let gone = BTreeSet::from([1, 2]);
    assert_eq!(
        plan_closing(&requests, &gone, false),
        SeasonResetPlan {
            decline: Vec::new(),
            trim: vec![(2, vec![21], 1, false), (1, vec![12], 1, true)],
        },
        "each loses only what it still waits for"
    );
    assert_eq!(
        plan_closing(&requests, &gone, true),
        SeasonResetPlan {
            decline: vec![2],
            trim: vec![(1, vec![12], 1, true), (3, vec![33], 1, true)],
        },
        "nothing is left: declined unless something came in"
    );
}

#[tokio::test]
async fn approval_during_confirmation_keeps_the_new_season_waiting() -> Result<()> {
    let kit = Kit::new("labelled-confirm-approval").await?;
    kit.row(3, 3, Some(r#"{"1":3,"2":3}"#)).await?;
    kit.request(1, 3, true, APPROVED, &[1]).await?;
    kit.request(2, 3, true, PENDING, &[2]).await?;
    kit.dub
        .set_titles(vec![series(31, TVDB, &[(0, false), (0, false)])]);
    let _alone = ARR_SCANS.lock().await;
    let gate = kit.dub.hold("/series?tvdbId=");
    let job = kit.job()?;
    let run = tokio::spawn(async move { run_sonarr(&job).await });
    eventually("confirmation", || async { Ok(kit.dub.holding()) }).await?;
    let db = &kit.scratch.db;
    db.execute(r#"UPDATE "media_request" SET "status"=2 WHERE "id"=2"#, &[])
        .await?;
    gate.add_permits(1);
    run.await??;
    assert_eq!(ints(db, REQUESTS).await?, [DECLINED, APPROVED]);
    let rows = db.media_by_ids(&[3], false).await?;
    assert_eq!(
        rows.first()
            .and_then(|m| m.service(1))
            .and_then(|s| s.season_statuses.get(&2)),
        Some(&PROCESSING)
    );
    Ok(())
}
