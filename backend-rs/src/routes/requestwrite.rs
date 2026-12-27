//! Request status changes: approve, decline and retry.
//!
//! The save runs the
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
        let mut entity = match lc.load(id).await {
            Ok(Some(entity)) => entity,
            Ok(None) => return ctx.error(404, "Request not found."),
            Err(e) => return Outcome::forward(format!("loading request {id} failed: {e:#}")),
        };
        let viewer_record = match ctx.state.db.user_record(viewer).await {
            Ok(Some(record)) => record,
            Ok(None) => return Outcome::forward(String::from("the viewer vanished")),
            Err(e) => return Outcome::forward(format!("loading the viewer failed: {e:#}")),
        };
        if entity.row.status != from {
            return ctx.error(409, conflict);
        }
        let downloads = if entity.media.as_ref().is_some_and(tracks_downloads) {
            Downloads::current()
        } else {
            Downloads::default()
        };
        // The answer's users print before the save: past it nothing is
        // handed on.
        for rel in [entity.requested_by.as_ref(), Some(&viewer_record)] {
            if let Err(why) = user_json(rel) {
                return Outcome::forward(why);
            }
        }
        entity.row.status = to;
        entity.row.modified_by_id = Some(viewer);
        entity.modified_by = Some(viewer_record);
        let saved = lc.write(&mut entity, true).await;
        // The hooks ask other servers: nobody else may wait for those.
        drop(guard);
        match saved {
            Ok(true) => lc.after_update(&mut entity).await,
            Ok(false) => {}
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
        ctx.json(&fail_on_err!(ctx, entity_json(ctx, &entity, &downloads)))
    })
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
    use axum::http::Method;
    use serde_json::json;

    use super::*;
    use crate::dbtx::scratch;
    use crate::routes::requestcreate::REQUEST_LOCK;
    use crate::routes::testkit::Kit;

    #[tokio::test]
    async fn a_request_is_judged_as_it_is_after_a_change() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("requestwrite-lock").await?;
        let db = &scratch.db;
        scratch::run(db, &scratch::PENDING_SEASON_ONE).await?;
        let kit = Kit::new("requestwrite-lock", db.clone(), json!({}))?;
        let held = REQUEST_LOCK.lock().await;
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
            scratch::ints(db, r#"SELECT "status" FROM "media_request""#).await?,
            [DECLINED],
            "left as it is"
        );
        Ok(())
    }
}
