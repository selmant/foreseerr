//! Requests that go where an admin sends the user's requests: which copies
//! are asked for, together or not at all, and what one press costs.

use super::tests::{answered, kit, post, servers, ADVANCED, MOVIE, NEW_MOVIE, PLAIN, SHOW};
use super::*;

use serde_json::json;

use crate::db::Db;
use crate::dbtx::scratch::{self, ints};
use crate::routes::autorequest::AutoRequest;
use crate::routes::testkit::Kit;

/// Users whose requests go to the labelled server 1 alone, and to both.
const DUB: (i64, i64) = (4, REQUEST);
const BOTH: (i64, i64) = (5, REQUEST);
const ADMIN_USER: (i64, i64) = (1, ADMIN);
/// A movie with both copies.
const TWO_COPIES: i64 = 9_200_004;

/// [`kit`] with those users and that movie.
async fn routed(tag: &str) -> anyhow::Result<(scratch::Scratch, Kit)> {
    let (scratch, kit) = kit(tag).await?;
    scratch::run(
        &scratch.db,
        &[
            r#"INSERT INTO "user" ("id", "email", "avatar", "permissions", "requestTargets") VALUES
                (4, 'dub@example.test', '', 32, '{"movie":[1],"tv":[1]}'),
                (5, 'both@example.test', '', 32, '{"movie":["standard",1],"tv":["standard",1]}')"#,
            r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "updatedAt") VALUES (3, 'movie', 9200004, 5, '2020-01-01 00:00:00')"#,
            r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status") VALUES (3, 1, 5)"#,
        ],
    )
    .await?;
    let movie = json!({"id": TWO_COPIES, "title": "M", "genres": [], "original_language": "en", "keywords": {"keywords": []}});
    crate::tmdb::remember_title_for_tests("movie", TWO_COPIES, "en", movie);
    Ok((scratch, kit))
}

fn movie(id: i64) -> Value {
    json!({"mediaType": "movie", "mediaId": id, "is4k": false})
}

/// Every request as `id slot seasons`, `+` marking one of a group.
async fn made(db: &Db) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    for id in ints(db, r#"SELECT "id" FROM "media_request" ORDER BY "id""#).await? {
        let Some(row) = db.request_by_id(id).await? else {
            continue;
        };
        let slot = match row.slot() {
            Slot::Standard => String::from("standard"),
            Slot::Uhd => String::from("4k"),
            Slot::Service(server) => format!("server {server}"),
        };
        let seasons: Vec<i64> = row.seasons.iter().map(|s| s.season_number).collect();
        let group = if row.request_group.is_some() { "+" } else { "" };
        out.push(if seasons.is_empty() {
            format!("{id} {slot}{group}")
        } else {
            format!("{id} {slot}{group} {seasons:?}")
        });
    }
    Ok(out)
}

/// What describes the default copies of the titles that were there before.
async fn default_rows(db: &Db) -> anyhow::Result<Vec<Map<String, Value>>> {
    let mut rows = db
        .rows(
            r#"SELECT * FROM "media" WHERE "id" <= 3 ORDER BY "id""#,
            &[],
        )
        .await?;
    rows.extend(
        db.rows(r#"SELECT * FROM "season" ORDER BY "id""#, &[])
            .await?,
    );
    Ok(rows)
}

#[tokio::test]
async fn a_press_asks_for_each_copy_the_user_lacks() -> anyhow::Result<()> {
    // Which movie, who asks, the answer, and the requests there are then.
    let cases = [
        (NEW_MOVIE, PLAIN, 201, vec!["1 standard"]),
        (NEW_MOVIE, DUB, 201, vec!["1 server 1"]),
        (NEW_MOVIE, BOTH, 201, vec!["1 standard+", "2 server 1+"]),
        // Only the original is there. The server never refused a request
        // for an available title, and for those users still doesn't.
        (MOVIE, PLAIN, 201, vec!["1 standard"]),
        (MOVIE, DUB, 201, vec!["1 server 1"]),
        (MOVIE, BOTH, 201, vec!["1 server 1"]),
        (TWO_COPIES, PLAIN, 201, vec!["1 standard"]),
        (TWO_COPIES, DUB, 409, vec![]),
        (TWO_COPIES, BOTH, 409, vec![]),
    ];
    for (index, (id, user, status, expected)) in cases.into_iter().enumerate() {
        let (scratch, kit) = routed(&format!("targets-movie-{index}")).await?;
        let db = &scratch.db;
        let before = default_rows(db).await?;
        let answer = post(&kit, user, movie(id)).await?;
        assert_eq!(answer.0, status, "user {} for {id}: {}", user.0, answer.1);
        assert_eq!(made(db).await?, expected, "user {} for {id}", user.0);
        assert_eq!(
            default_rows(db).await?,
            before,
            "no title that was there changes"
        );
        if user == BOTH || user == DUB {
            assert_eq!(post(&kit, user, movie(id)).await?.0, 409, "asked for");
            assert_eq!(made(db).await?, expected, "and nothing more is made");
        }
    }
    Ok(())
}

#[tokio::test]
async fn requests_made_together_answer_with_the_standard_one() -> anyhow::Result<()> {
    let (scratch, kit) = routed("targets-answer").await?;
    let db = &scratch.db;
    let keys = ["id", "serverId", "isServiceRequest"];
    let (_, answer) = post(&kit, BOTH, movie(NEW_MOVIE)).await?;
    assert_eq!(
        answered(&answer, &keys),
        [json!(1), Value::Null, json!("absent")],
        "the standard copy's"
    );
    let groups = r#"SELECT DISTINCT "requestGroup" AS "group" FROM "media_request""#;
    let stored = db.rows(groups, &[]).await?;
    assert_eq!(stored.len(), 1, "one group: {stored:?}");
    assert_eq!(
        answer.get("requestGroup"),
        stored.first().and_then(|r| r.get("group")),
        "which the answer names"
    );
    assert_eq!(
        ints(
            db,
            r#"SELECT "status" FROM "media" WHERE "tmdbId" = 9200002"#
        )
        .await?,
        [M_PENDING],
        "the standard copy is pending"
    );

    // The movie is there as the original: the dub's request is alone.
    let (_, answer) = post(&kit, BOTH, movie(MOVIE)).await?;
    assert_eq!(
        answered(&answer, &keys),
        [json!(3), json!(1), json!(true)],
        "the only one made"
    );
    assert_eq!(answer.get("requestGroup"), None, "and no group");

    // One copy asked for before: only the other is left.
    scratch::run(db, &[r#"DELETE FROM "media_request" WHERE "id" = 1"#]).await?;
    scratch::run(
        db,
        &[r#"UPDATE "media" SET "status" = 1 WHERE "tmdbId" = 9200002"#],
    )
    .await?;
    let (status, answer) = post(&kit, BOTH, movie(NEW_MOVIE)).await?;
    assert_eq!(status, 201, "the original is missing again: {answer}");
    assert_eq!(answer.get("isServiceRequest"), None, "asked for alone");
    Ok(())
}

#[tokio::test]
async fn each_copy_gets_the_seasons_it_lacks() -> anyhow::Result<()> {
    // Season 1 is there as the original, season 2 on server 1.
    for (user, expected) in [
        (PLAIN, vec!["1 standard [2, 3]"]),
        (DUB, vec!["1 server 1 [1, 3]"]),
        (BOTH, vec!["1 standard+ [2, 3]", "2 server 1+ [1, 3]"]),
    ] {
        let (scratch, kit) = routed(&format!("targets-seasons-{}", user.0)).await?;
        let db = &scratch.db;
        let before = default_rows(db).await?;
        // `is4k` left out: that skips the checks of the standard copy alone.
        let ask = json!({"mediaType": "tv", "mediaId": SHOW, "seasons": [1, 2, 3]});
        let (status, answer) = post(&kit, user, ask.clone()).await?;
        assert_eq!(status, 201, "user {}: {answer}", user.0);
        assert_eq!(made(db).await?, expected, "user {}", user.0);
        assert_eq!(default_rows(db).await?, before, "the library is untouched");
        let used = db.tv_quota_used(user.0, None).await?;
        let seasons = if user == BOTH { 3 } else { 2 };
        assert_eq!(used, seasons, "each season asked for counts once");
        if user != PLAIN {
            let again = post(&kit, user, ask).await?;
            assert_eq!(again.0, 202, "nothing left: {}", again.1);
            assert_eq!(made(db).await?, expected, "nothing made");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_body_only_routes_a_request_with_the_permission() -> anyhow::Result<()> {
    let (scratch, mut kit) = routed("targets-advanced").await?;
    let mut settings = servers();
    if let Some(radarr) = settings
        .pointer_mut("/radarr")
        .and_then(Value::as_array_mut)
    {
        radarr.push(json!({"id": 3, "name": "4K", "is4k": true, "isDefault": true}));
    }
    kit.state
        .settings
        .update(|doc| crate::settings::merge(doc, settings.clone()))
        .await?;
    kit.settings = Arc::new(crate::settings::Settings::from_file_value(settings, None)?);
    let db = &scratch.db;
    scratch::run(
        db,
        &[r#"UPDATE "user" SET "requestTargets" = '{"movie":["standard",1],"tv":null}' WHERE "id" = 2"#],
    )
    .await?;
    let ask = |extra: Value| {
        let mut body = movie(NEW_MOVIE);
        crate::settings::merge(&mut body, extra);
        body
    };
    let clear = [r#"DELETE FROM "media" WHERE "tmdbId" = 9200002"#];
    let options = json!({"profileId": 9, "rootFolder": "/x", "tags": [7]});
    let both = ["1 standard+", "2 server 1+"];
    for (user, extra, expected) in [
        // The options are the default server's.
        (ADVANCED, options.clone(), both.as_slice()),
        (ADVANCED, json!({"serverId": -1}), both.as_slice()),
        (ADVANCED, json!({"serverId": 0}), &["1 standard"]),
        (ADVANCED, json!({"serverId": 2}), &["1 standard"]),
        (
            ADVANCED,
            json!({"serverId": 1, "isServiceRequest": true}),
            &["1 server 1"],
        ),
        // Deleted meanwhile, or one for 4K: that names no server.
        (ADVANCED, json!({"serverId": 9}), both.as_slice()),
        (ADVANCED, json!({"serverId": 3}), both.as_slice()),
        (
            ADMIN_USER,
            json!({"userId": 4, "serverId": 9, "profileId": 9}),
            &["1 server 1"],
        ),
        (DUB, json!({"serverId": 0}), &["1 server 1"]),
        (
            PLAIN,
            json!({"serverId": 1, "isServiceRequest": true}),
            &["1 standard"],
        ),
        // For another user: where that one's requests go.
        (
            ADMIN_USER,
            json!({"userId": 4, "serverId": -1}),
            &["1 server 1"],
        ),
        (ADMIN_USER, json!({"userId": 5}), both.as_slice()),
        (ADMIN_USER, json!({"is4k": true, "userId": 1}), &["1 4k"]),
    ] {
        let (status, answer) = post(&kit, user, ask(extra.clone())).await?;
        assert_eq!(status, 201, "user {} {extra}: {answer}", user.0);
        assert_eq!(made(db).await?, expected, "user {} {extra}", user.0);
        if extra == options {
            for (id, profile) in [(1, Some(9)), (2, None)] {
                let row = db.request_by_id(id).await?;
                assert_eq!(
                    row.map(|r| (r.profile_id, r.tags.is_some())),
                    Some((profile, profile.is_some())),
                    "request {id}"
                );
            }
        }
        scratch::run(db, &clear).await?;
        scratch::run(
            db,
            &[r#"DELETE FROM "sqlite_sequence" WHERE "name" = 'media_request'"#],
        )
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn episodes_are_for_the_standard_copy_alone() -> anyhow::Result<()> {
    let (scratch, kit) = routed("targets-episodes").await?;
    let ask = json!({
        "mediaType": "tv", "mediaId": SHOW, "is4k": false,
        "episodeSelection": {"type": "single", "episodeTvdbId": 1}
    });
    let (status, answer) = post(&kit, DUB, ask.clone()).await?;
    assert_eq!(
        (status, answer.get("message").and_then(Value::as_str)),
        (400, Some(SEASONS_ONLY)),
        "whole seasons only"
    );
    let standard = post(&kit, PLAIN, ask.clone()).await?;
    assert_eq!(
        post(&kit, BOTH, ask).await?,
        standard,
        "as for a standard request"
    );
    assert_ne!(standard.0, 400, "which gets further");
    assert!(made(&scratch.db).await?.is_empty(), "nothing was made");
    Ok(())
}

#[tokio::test]
async fn all_copies_are_asked_for_or_none() -> anyhow::Result<()> {
    let (scratch, kit) = routed("targets-atomic").await?;
    let db = &scratch.db;
    scratch::run(
        db,
        &[r#"CREATE TRIGGER "refuse_dub" BEFORE INSERT ON "media_request" WHEN NEW."isServiceRequest" = 1 BEGIN SELECT RAISE(ABORT, 'dub refused'); END"#],
    )
    .await?;
    assert_eq!(post(&kit, BOTH, movie(NEW_MOVIE)).await?.0, 500, "refused");
    assert!(made(db).await?.is_empty(), "the standard one neither");
    let media = r#"SELECT "id" FROM "media" WHERE "tmdbId" = 9200002"#;
    assert!(ints(db, media).await?.is_empty(), "nor the title");
    Ok(())
}

#[tokio::test]
async fn one_press_counts_once() -> anyhow::Result<()> {
    let (scratch, kit) = routed("targets-quota").await?;
    let db = &scratch.db;
    scratch::run(
        db,
        &[r#"UPDATE "user" SET "movieQuotaLimit" = 1, "movieQuotaDays" = 7, "tvQuotaLimit" = 3, "tvQuotaDays" = 7 WHERE "id" = 5"#],
    )
    .await?;
    let used = || async {
        anyhow::Ok((
            db.movie_quota_used(5, None).await?,
            db.tv_quota_used(5, None).await?,
        ))
    };
    assert_eq!(post(&kit, BOTH, movie(NEW_MOVIE)).await?.0, 201, "two rows");
    assert_eq!(used().await?, (1, 0), "one movie");
    assert_eq!(post(&kit, BOTH, movie(MOVIE)).await?.0, 403, "the limit");

    let seasons =
        |list: Value| json!({"mediaType": "tv", "mediaId": SHOW, "is4k": false, "seasons": list});
    let (status, answer) = post(&kit, BOTH, seasons(json!([1, 2, 3, 4]))).await?;
    assert_eq!(
        status, 403,
        "four seasons, if not all in one copy: {answer}"
    );
    let (status, answer) = post(&kit, BOTH, seasons(json!([1, 2, 3]))).await?;
    assert_eq!(status, 201, "{answer}");
    assert_eq!(used().await?, (1, 3), "seasons 1, 2 and 3");
    assert_eq!(post(&kit, BOTH, seasons(json!([4]))).await?.0, 403, "spent");

    // Declining one copy leaves what the other asks for.
    let decline = |id: i64| format!(r#"UPDATE "media_request" SET "status" = 3 WHERE "id" = {id}"#);
    scratch::run(db, &[&decline(1), &decline(3)]).await?;
    assert_eq!(
        used().await?,
        (1, 2),
        "the dub of the movie and two seasons"
    );
    scratch::run(db, &[&decline(2), &decline(4)]).await?;
    assert_eq!(used().await?, (0, 0), "all declined");
    Ok(())
}

#[tokio::test]
async fn a_deleted_server_is_no_target_any_more() -> anyhow::Result<()> {
    let (scratch, kit) = routed("targets-late").await?;
    // Deleted while the request waited: only the latest settings know.
    kit.state
        .settings
        .update(|doc| {
            if let Some(doc) = doc.as_object_mut() {
                doc.insert(
                    String::from("radarr"),
                    json!([{"id": 0, "isDefault": true, "is4k": false}]),
                );
            }
        })
        .await?;
    let (status, answer) = post(&kit, DUB, movie(NEW_MOVIE)).await?;
    assert_eq!(status, 201, "{answer}");
    assert_eq!(made(&scratch.db).await?, ["1 standard"], "back to standard");
    Ok(())
}

#[tokio::test]
async fn the_watchlist_follows_the_same_rule_once() -> anyhow::Result<()> {
    let (scratch, kit) = routed("targets-auto").await?;
    let db = &scratch.db;
    let sync = |id: i64| {
        let settings = Arc::clone(&kit.settings);
        crate::routes::autorequest::create(Arc::clone(&kit.state), settings, 5, movie(id))
    };
    assert_eq!(sync(NEW_MOVIE).await?, AutoRequest::Created, "both copies");
    assert_eq!(sync(MOVIE).await?, AutoRequest::Created, "the dub");
    let expected = ["1 standard+", "2 server 1+", "3 server 1"];
    assert_eq!(made(db).await?, expected, "as a press would");
    let auto = r#"SELECT COUNT(*) FROM "media_request" WHERE "isAutoRequest" = true"#;
    assert_eq!(ints(db, auto).await?, [3], "marked as automatic");
    // Declined: the next sync doesn't bring them back.
    scratch::run(
        db,
        &[
            r#"UPDATE "media_request" SET "status" = 3"#,
            r#"UPDATE "media" SET "status" = 1 WHERE "tmdbId" = 9200002"#,
        ],
    )
    .await?;
    for id in [NEW_MOVIE, MOVIE] {
        let again = sync(id).await?;
        assert!(
            matches!(again, AutoRequest::Refused { status: 409, .. }),
            "{again:?}"
        );
    }
    assert_eq!(made(db).await?, expected, "nothing new");
    Ok(())
}

#[test]
fn a_season_asked_for_twice_is_one_unit() {
    let units = |list: &[(i64, &[i64])]| press_units(list.iter().copied());
    assert_eq!(units(&[(2, &[1, 2])]), 2, "alone");
    assert_eq!(units(&[(2, &[1, 2]), (2, &[2, 3])]), 3, "the union");
    assert_eq!(
        units(&[(3, &[1]), (1, &[1])]),
        3,
        "seasons dropped later stay charged"
    );
    assert_eq!(units(&[]), 0, "nothing");
}
