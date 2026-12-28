//! Request status changes: approve, decline and retry.
//!
//! Requests one press made for several copies are approved or declined
//! together; a retry is for one alone. The save runs the
//! request lifecycle (`crate::lifecycle`), which sends to Radarr or Sonarr
//! and notifies, and the answer is the entity as Node leaves it.

use std::future::Future;
use std::pin::Pin;

use serde_json::{Map, Value};

use super::blocklist::plain_integer;
use super::draft::fail_on_err;
use super::request::{columns, count_of, episodes_json, seasons_json};
use super::{Outcome, Ready};
use crate::downloads::Downloads;
use crate::lifecycle::{Entity, Lc, APPROVED, DECLINED, FAILED, PENDING};
use crate::media::{media_json, tracks_downloads};
use crate::user::embedded_json;

type Native<'a> = Pin<Box<dyn Future<Output = Outcome> + Send + 'a>>;

/// `Permission.MANAGE_REQUESTS`.
const MANAGE_REQUESTS: i64 = 16;

/// `POST /request/{id}/approve`, `/decline` and `/retry`.
pub(super) fn status<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let viewer = match ctx
            .no_query()
            .and_then(|()| ctx.authenticated(MANAGE_REQUESTS))
        {
            Ok(user) => user.id,
            Err(why) => return Outcome::forward(why),
        };
        let mut parts = ctx.req.uri.path().rsplit('/');
        let action = parts.next().unwrap_or("");
        let Some(id) = parts.next().and_then(plain_integer) else {
            return Outcome::forward(String::from("the id must be an integer"));
        };
        let (from, to, conflict) = match action {
            "approve" => (
                PENDING,
                APPROVED,
                "Only pending requests can be approved or declined.",
            ),
            "decline" => (
                PENDING,
                DECLINED,
                "Only pending requests can be approved or declined.",
            ),
            "retry" => (FAILED, APPROVED, "Only failed requests can be retried."),
            _ => return Outcome::forward(String::from("the validator rejects other statuses")),
        };
        let lc = Lc {
            state: std::sync::Arc::clone(&ctx.shared),
            settings: std::sync::Arc::clone(&ctx.settings),
        };
        // A replacement of the request must not come between reading and
        // saving it: the status would go to a selection nobody judged, and
        // the send would be taken for an outdated one.
        let guard = super::requestcreate::REQUEST_LOCK.lock().await;
        let entity = match lc.load(id).await {
            Ok(Some(entity)) => entity,
            Ok(None) => return ctx.error(404, "Request not found."),
            Err(e) => return Outcome::forward(format!("loading request {id} failed: {e:#}")),
        };
        let viewer_record = match ctx.state.db.user_record(viewer).await {
            Ok(Some(record)) => record,
            Ok(None) => return Outcome::forward(String::from("the viewer vanished")),
            Err(e) => return Outcome::forward(format!("loading the viewer failed: {e:#}")),
        };
        let mut decided = Vec::new();
        if from == PENDING {
            match others_pending(ctx, &lc, &entity).await {
                Ok(others) => decided = others,
                Err(e) => return Outcome::forward(format!("loading the group failed: {e:#}")),
            }
        }
        // The one asked about answers, also when only others were pending.
        let mut unchanged = None;
        if entity.row.status == from {
            decided.push(entity);
            decided.sort_by_key(|e| e.row.id);
        } else if decided.is_empty() {
            return ctx.error(409, conflict);
        } else {
            unchanged = Some(entity);
        }
        let downloads = if decided
            .iter()
            .chain(&unchanged)
            .any(|e| e.media.as_ref().is_some_and(tracks_downloads))
        {
            Downloads::current()
        } else {
            Downloads::default()
        };
        // The answer's users print before the save: past it nothing is
        // handed on.
        let requesters = decided.iter().map(|e| e.requested_by.as_ref());
        for rel in requesters.chain([Some(&viewer_record)]) {
            if let Err(why) = user_json(rel) {
                return Outcome::forward(why);
            }
        }
        for entity in &mut decided {
            entity.row.status = to;
            entity.row.modified_by_id = Some(viewer);
            entity.modified_by = Some(viewer_record.clone());
        }
        let _deliveries = lc.state.sends.deliveries(&decided);
        let changed = lc.write_all(&mut decided).await;
        // The hooks ask other servers: nobody else may wait for those.
        drop(guard);
        match changed {
            Ok(changed) => lc.after_updates(&mut decided, &changed).await,
            Err(e) => {
                tracing::error!("Error processing request update: {e:#}");
                if crate::db::is_unique_violation(&e) {
                    return ctx.error(
                        409,
                        "An ongoing episode request already exists for this series.",
                    );
                }
                return ctx.error(404, "Request not found.");
            }
        }
        let Some(entity) = decided.iter().chain(&unchanged).find(|e| e.row.id == id) else {
            return ctx.error(404, "Request not found.");
        };
        ctx.json(&fail_on_err!(ctx, entity_json(ctx, entity, &downloads)))
    })
}

/// The other requests of the same press that still wait for a decision.
pub(super) async fn others_pending(
    ctx: &Ready<'_>,
    lc: &Lc,
    entity: &Entity,
) -> anyhow::Result<Vec<Entity>> {
    let groups = entity.row.request_group.as_slice();
    let mut others = Vec::new();
    for row in ctx.state.db.requests_in_groups(groups).await? {
        if row.id != entity.row.id && row.status == PENDING {
            others.extend(lc.load(row.id).await?);
        }
    }
    Ok(others)
}

/// A request's user relation as the answer prints it (`User.toJSON`,
/// without the eager settings).
fn user_json(rel: Option<&crate::lifecycle::UserRel>) -> Result<Value, String> {
    rel.map_or(Ok(Value::Null), |(u, _)| {
        embedded_json(u).map_err(str::to_owned)
    })
}

/// The request as `findOne` with `requestedBy` and `modifiedBy` builds it,
/// after the handler and the hooks changed it.
fn entity_json(ctx: &Ready<'_>, e: &Entity, downloads: &Downloads) -> Result<Value, String> {
    let mut out = Map::new();
    columns(&mut out, &e.row);
    out.insert(
        String::from("requestedBy"),
        user_json(e.requested_by.as_ref())?,
    );
    out.insert(
        String::from("modifiedBy"),
        user_json(e.modified_by.as_ref())?,
    );
    out.insert(
        String::from("media"),
        e.media.as_ref().map_or(Value::Null, |m| {
            media_json(m, &ctx.settings, downloads, true)
        }),
    );
    out.insert(String::from("seasons"), seasons_json(&e.row.seasons));
    out.insert(String::from("episodes"), episodes_json(&e.row.episodes));
    out.insert(String::from("seasonCount"), count_of(&e.row.seasons));
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::http::Method;
    use serde_json::json;

    use crate::dbtx::scratch::{self, ints};
    use crate::fakearr::{default_copies, eventually, notifications, FakeArr};
    use crate::routes::testkit::Kit;

    const MOVIE: i64 = 9_300_001;
    const STATUSES: &str = r#"SELECT "status" FROM "media_request" ORDER BY "id""#;

    /// Requests 1 (standard) and 2 (labelled server 1), made together for a
    /// movie nobody has, and 3 for the dub alone; both servers and where
    /// the notifications go.
    struct Group {
        scratch: scratch::Scratch,
        original: FakeArr,
        dub: FakeArr,
        hook: FakeArr,
        kit: Kit,
    }

    impl Group {
        async fn new(tag: &str) -> anyhow::Result<Self> {
            let film = json!({"id": MOVIE, "title": "Film", "release_date": "1999-10-15"});
            crate::tmdb::remember_title_for_tests("movie", MOVIE, "en", film);
            let scratch = scratch::sqlite(tag).await?;
            scratch::run(
                &scratch.db,
                &[
                    r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (1, 'admin@example.test', '', 2), (2, 'user@example.test', '', 32)"#,
                    r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (1, 'movie', 9300001, 2)"#,
                    r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "isServiceRequest", "serverId", "requestGroup") VALUES
                        (1, 1, 'movie', 1, 2, false, NULL, 'a'), (2, 1, 'movie', 1, 2, true, 1, 'a'), (3, 1, 'movie', 1, 1, true, 1, NULL)"#,
                ],
            )
            .await?;
            let original = FakeArr::start(Vec::new()).await?;
            let dub = FakeArr::start(Vec::new()).await?;
            let hook = FakeArr::start(Vec::new()).await?;
            let servers = json!([original.entry(0, None), dub.entry(1, Some("Dub"))]);
            let settings = json!({"radarr": servers, "notifications": notifications(&hook)});
            let kit = Kit::new(tag, scratch.db.clone(), settings)?;
            Ok(Self {
                scratch,
                original,
                dub,
                hook,
                kit,
            })
        }

        async fn act(&self, id: i64, action: &str) -> anyhow::Result<(u16, Value)> {
            let uri = format!("/api/v1/request/{id}/{action}");
            let call = (Method::POST, uri.as_str());
            self.kit.call(status, call, Some((1, 2)), None).await
        }

        /// The events sent, once there are `count`; a moment later still.
        async fn events(&self, count: usize) -> anyhow::Result<Vec<String>> {
            eventually("the notifications", || async {
                Ok(self.hook.hooks().len() >= count)
            })
            .await?;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let mut events: Vec<String> = self
                .hook
                .hooks()
                .iter()
                .filter_map(|h| h.get("event").and_then(Value::as_str).map(str::to_owned))
                .collect();
            events.sort();
            Ok(events)
        }
    }

    #[tokio::test]
    async fn approving_one_request_of_a_group_approves_all() -> anyhow::Result<()> {
        // Whichever of the two is named.
        for id in [1, 2] {
            let group = Group::new(&format!("requestwrite-approve-{id}")).await?;
            let (status, answer) = group.act(id, "approve").await?;
            assert_eq!(status, 200, "{answer}");
            assert_eq!(
                (answer.get("id"), answer.get("status")),
                (Some(&json!(id)), Some(&json!(APPROVED))),
                "the request asked about answers"
            );
            assert_eq!(
                ints(&group.scratch.db, STATUSES).await?,
                [APPROVED, APPROVED, PENDING],
                "not the one made alone"
            );
            for server in [&group.original, &group.dub] {
                eventually("the add", || async { Ok(!server.writes().is_empty()) }).await?;
                assert_eq!(server.writes(), ["POST /movie"], "added once to each");
            }
            assert_eq!(
                group.events(1).await?,
                ["Movie Request Approved (Standard + Dub)"],
                "told once"
            );
            assert_eq!(group.act(id, "approve").await?.0, 409, "nothing is left");
        }
        Ok(())
    }

    #[tokio::test]
    async fn declining_a_group_declines_all() -> anyhow::Result<()> {
        let group = Group::new("requestwrite-decline").await?;
        let db = &group.scratch.db;
        assert_eq!(group.act(2, "decline").await?.0, 200, "declined");
        assert_eq!(
            ints(db, STATUSES).await?,
            [DECLINED, DECLINED, PENDING],
            "both"
        );
        let modified = r#"SELECT "modifiedById" FROM "media_request" WHERE "id" < 3"#;
        assert_eq!(ints(db, modified).await?, [1, 1], "by the admin");
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media""#).await?,
            [1],
            "the standard copy isn't pending any more"
        );
        assert_eq!(
            group.events(1).await?,
            ["Movie Request Declined (Standard + Dub)"],
            "told once"
        );
        assert!(group.original.calls().is_empty(), "nothing is sent");
        assert!(group.dub.calls().is_empty(), "nowhere");
        Ok(())
    }

    #[tokio::test]
    async fn only_the_pending_requests_of_a_group_are_decided() -> anyhow::Result<()> {
        let group = Group::new("requestwrite-rest").await?;
        let db = &group.scratch.db;
        scratch::run(
            db,
            &[
                r#"UPDATE "media_request" SET "status" = 5 WHERE "id" = 1"#,
                r#"UPDATE "media" SET "status" = 5"#,
            ],
        )
        .await?;
        let before = default_copies(db).await?;
        let (status, answer) = group.act(1, "approve").await?;
        assert_eq!(status, 200, "the dub still waits: {answer}");
        assert_eq!(answer.get("status"), Some(&json!(5)), "as it is");
        assert_eq!(ints(db, STATUSES).await?, [5, APPROVED, PENDING], "the dub");
        assert_eq!(
            group.events(1).await?,
            ["Movie Request Approved (Dub)"],
            "and only that is told"
        );
        assert_eq!(default_copies(db).await?, before, "the original as it was");

        // A retry is for one copy.
        scratch::run(db, &[r#"UPDATE "media_request" SET "status" = 4"#]).await?;
        assert_eq!(group.act(2, "retry").await?.0, 200, "retried");
        assert_eq!(ints(db, STATUSES).await?, [4, APPROVED, 4], "alone");
        Ok(())
    }

    #[tokio::test]
    async fn a_group_that_cant_be_saved_stays_pending() -> anyhow::Result<()> {
        let group = Group::new("requestwrite-atomic").await?;
        let db = &group.scratch.db;
        scratch::run(
            db,
            &[r#"CREATE TRIGGER "refuse_dub" BEFORE UPDATE ON "media_request" WHEN NEW."id" = 2 BEGIN SELECT RAISE(ABORT, 'dub refused'); END"#],
        )
        .await?;
        assert_eq!(group.act(1, "approve").await?.0, 404, "as a failed save");
        assert_eq!(ints(db, STATUSES).await?, [PENDING; 3], "none of them");
        assert!(group.original.calls().is_empty(), "nothing was sent");
        Ok(())
    }

    #[tokio::test]
    async fn a_group_is_judged_as_it_is_after_a_change() -> anyhow::Result<()> {
        let group = Group::new("requestwrite-group-lock").await?;
        let db = &group.scratch.db;
        let held = crate::routes::requestcreate::REQUEST_LOCK.lock().await;
        let change = async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            // As when the dub's server is deleted.
            crate::serviceslot::retire(db, "movie", 1).await?;
            drop(held);
            anyhow::Ok(())
        };
        let (answer, changed) = tokio::join!(group.act(1, "approve"), change);
        changed?;
        assert_eq!(answer?.0, 200, "the original still waited");
        assert_eq!(
            ints(db, STATUSES).await?,
            [APPROVED, DECLINED, DECLINED],
            "the dub's stays declined"
        );
        assert_eq!(
            group.events(1).await?,
            ["Movie Request Approved"],
            "and only the original is told"
        );
        assert!(group.dub.calls().is_empty(), "nothing is sent for it");
        Ok(())
    }

    #[tokio::test]
    async fn a_hanging_server_holds_up_no_other_decision() -> anyhow::Result<()> {
        let group = Group::new("requestwrite-group-hanging").await?;
        let db = &group.scratch.db;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut dub = group.dub.entry(1, Some("Dub"));
        crate::settings::merge(
            &mut dub,
            json!({"port": listener.local_addr()?.port(), "tagRequests": true}),
        );
        let kit = Kit::new(
            "requestwrite-group-hanging-now",
            db.clone(),
            json!({"radarr": [group.original.entry(0, None), dub]}),
        )?;
        let act = |uri: &'static str| kit.call(status, (Method::POST, uri), Some((1, 2)), None);
        let slow = act("/api/v1/request/1/approve");
        tokio::pin!(slow);
        let _connection = tokio::select! {
            answer = &mut slow => anyhow::bail!("answered without the dub's server: {answer:?}"),
            connection = listener.accept() => connection?,
        };
        let quick = act("/api/v1/request/3/decline");
        let wait = std::time::Duration::from_secs(20);
        // Keep polling both listeners of the slow approval. Suspending
        // the whole future at accept() can strand the standard copy in a
        // SQLite transaction even though only the dub's HTTP call is hung.
        let answer = tokio::select! {
            answer = &mut slow => anyhow::bail!("slow request finished first: {answer:?}"),
            result = tokio::time::timeout(wait, quick) => result??,
        };
        assert_eq!(answer.0, 200, "declined: {:?}", answer.1);
        assert_eq!(
            ints(db, STATUSES).await?,
            [APPROVED, APPROVED, DECLINED],
            "both of the slow press were written"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_request_is_judged_as_it_is_after_a_change() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("requestwrite-lock").await?;
        let db = &scratch.db;
        scratch::run(db, &scratch::PENDING_SEASON_ONE).await?;
        let kit = Kit::new("requestwrite-lock", db.clone(), json!({}))?;
        let held = crate::routes::requestcreate::REQUEST_LOCK.lock().await;
        let change = async {
            // Time to read the request, were it not to wait.
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            scratch::run(db, &[r#"UPDATE "media_request" SET "status" = 3"#]).await?;
            drop(held);
            anyhow::Ok(())
        };
        let approve = kit.call(
            status,
            (Method::POST, "/api/v1/request/1/approve"),
            Some((1, 2)),
            None,
        );
        let (answer, changed) = tokio::join!(approve, change);
        changed?;
        assert_eq!(answer?.0, 409, "no longer pending");
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media_request""#).await?,
            [DECLINED],
            "left as it is"
        );
        Ok(())
    }
}
