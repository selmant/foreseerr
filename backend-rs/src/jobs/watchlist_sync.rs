//! `plex-watchlist-sync`: `server/lib/watchlistsync.ts`.
//!
//! For every user with a Plex token, auto-request permissions and watchlist
//! sync turned on, the first page of their Plex watchlist is requested
//! (`MediaRequest.request(..., { isAutoRequest: true })`, through
//! `routes::autorequest`) unless the title is blocklisted, or already
//! available or requested by an earlier sync in every copy the user's
//! requests go to (`crate::requesttargets`).

use std::sync::Arc;

use anyhow::Result;
use serde_json::{Map, Value};

use super::syncutil::{boolean, int, text};
use super::JobCtx;
use crate::db::{Bind, Db, MediaRow};
use crate::plexwatchlist::Item;
use crate::requesttargets;
use crate::routes::autorequest::{self, AutoRequest};
use crate::serviceslot::Slot;

/// `Permission` bits.
const ADMIN: i64 = 2;
const AUTO_REQUEST: i64 = 8_388_608;
const AUTO_REQUEST_MOVIE: i64 = 16_777_216;
const AUTO_REQUEST_TV: i64 = 33_554_432;
/// `MediaStatus`.
const UNKNOWN: i64 = 1;
const AVAILABLE: i64 = 5;
const BLOCKLISTED: i64 = 6;
const DELETED: i64 = 7;

/// `user.hasPermission(bits, { type: 'or' })`.
const fn has_any(permissions: i64, bits: i64) -> bool {
    permissions & ADMIN != 0 || permissions & bits != 0
}

/// A whole TMDB/TVDB id as JavaScript compares it (`NaN` matches nothing).
fn whole(n: f64) -> Option<i64> {
    (n.is_finite() && n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0)
        .then(|| format!("{n:.0}").parse().ok())
        .flatten()
}

/// `'tv'` for Plex shows, `'movie'` otherwise.
fn media_type(item: &Item) -> &'static str {
    if item.kind.as_ref().and_then(Value::as_str) == Some("show") {
        "tv"
    } else {
        "movie"
    }
}

/// `watchlistSync.syncWatchlist()`.
///
/// # Errors
///
/// Database errors, which end the run as an exception ends Node's.
pub async fn run(job: &JobCtx) -> Result<()> {
    let users = job
        .state
        .db
        .rows(
            r#"SELECT CAST("u"."id" AS BIGINT) AS "id", "u"."plexToken" AS "plexToken", CAST("u"."permissions" AS BIGINT) AS "permissions", "s"."watchlistSyncMovies" AS "movies", "s"."watchlistSyncTv" AS "tv", "u"."requestTargets" AS "requestTargets" FROM "user" "u" LEFT JOIN "user_settings" "s" ON "s"."userId" = "u"."id" WHERE "u"."plexToken" != '' ORDER BY "u"."id" ASC"#,
            &[],
        )
        .await?;
    for user in &users {
        if job.cancelled() {
            break;
        }
        sync_user(job, user).await?;
    }
    Ok(())
}

/// `syncUserWatchlist(user)`.
async fn sync_user(job: &JobCtx, user: &Map<String, Value>) -> Result<()> {
    let Some(token) = text(user, "plexToken").filter(|t| !t.is_empty()) else {
        return Ok(());
    };
    let user_id = int(user, "id").unwrap_or(0);
    let permissions = int(user, "permissions").unwrap_or(0);
    if !has_any(
        permissions,
        AUTO_REQUEST | AUTO_REQUEST_MOVIE | AUTO_REQUEST_TV,
    ) {
        return Ok(());
    }
    let (movies, tv) = (boolean(user, "movies"), boolean(user, "tv"));
    if !movies && !tv {
        return Ok(());
    }
    let page = match crate::plexwatchlist::watchlist(&job.state.outbound, &token, 0.0).await {
        Ok(page) => page,
        Err(why) => {
            tracing::warn!(
                label = "Plex Watchlist Sync",
                user_id,
                "Skipping a watchlist Foreseerr can't read: {}",
                why.0
            );
            return Ok(());
        }
    };
    let ids: Vec<i64> = page.items.iter().filter_map(|i| whole(i.tmdb_id)).collect();
    let known = related_media(job, &ids).await;
    let auto_requested = auto_requested(&job.state.db, user_id, &ids).await?;
    let settings = job.current_settings().await?;
    let own_targets = text(user, "requestTargets");
    let targets = |kind| requesttargets::effective(&settings, own_targets.as_deref(), kind);
    let (movie_targets, tv_targets) = (targets("movie"), targets("tv"));
    for item in &page.items {
        let kind = media_type(item);
        let targets = if kind == "movie" {
            &movie_targets
        } else {
            &tv_targets
        };
        if !wanted(whole(item.tmdb_id), kind, targets, &known, &auto_requested) {
            continue;
        }
        request_item(job, user_id, permissions, (movies, tv), item).await?;
    }
    Ok(())
}

/// Whether one of the copies the user's requests go to (`targets`) is still
/// to be requested: the title isn't blocklisted, this copy isn't there and
/// the user's syncs didn't ask for it before. The request then goes to
/// those copies alone.
fn wanted(
    tmdb: Option<i64>,
    kind: &str,
    targets: &[Slot],
    known: &[MediaRow],
    auto_requested: &[(String, i64, Slot)],
) -> bool {
    let media: Vec<&MediaRow> = known
        .iter()
        .filter(|m| Some(m.tmdb_id) == tmdb && m.media_type == kind)
        .collect();
    if media.iter().any(|m| m.status == BLOCKLISTED) {
        return false;
    }
    targets.iter().any(|slot| {
        let asked = auto_requested
            .iter()
            .any(|(k, t, s)| k == kind && Some(*t) == tmdb && s == slot);
        let there = media.iter().any(|m| {
            let status = m.status_in(*slot);
            if kind == "movie" {
                status != UNKNOWN && status != DELETED
            } else {
                status == AVAILABLE
            }
        });
        !asked && !there
    })
}

/// One watchlist item's request.
async fn request_item(
    job: &JobCtx,
    user_id: i64,
    permissions: i64,
    (movies, tv): (bool, bool),
    item: &Item,
) -> Result<()> {
    let title = item
        .title
        .as_ref()
        .map(|t| crate::media::js_string(Some(t)).into_owned())
        .unwrap_or_default();
    let show = item.kind.as_ref().and_then(Value::as_str) == Some("show");
    let tvdb = item.tvdb_id.filter(|t| *t != 0.0 && !t.is_nan());
    if show && tvdb.is_none() {
        tracing::error!(
            label = "Watchlist Sync",
            user_id,
            media_title = %title,
            error_message = "Missing TVDB ID from Plex Metadata",
            "Failed to create media request from watchlist"
        );
        return Ok(());
    }
    let is_movie = item.kind.as_ref().and_then(Value::as_str) == Some("movie");
    if ((!has_any(permissions, AUTO_REQUEST | AUTO_REQUEST_MOVIE) || !movies) && is_movie)
        || ((!has_any(permissions, AUTO_REQUEST | AUTO_REQUEST_TV) || !tv) && show)
    {
        return Ok(());
    }
    let mut body = Map::new();
    body.insert(
        String::from("mediaId"),
        whole(item.tmdb_id).map_or(Value::Null, Value::from),
    );
    body.insert(String::from("mediaType"), Value::from(media_type(item)));
    if show {
        body.insert(String::from("seasons"), Value::from("all"));
    }
    if let Some(tvdb) = item.tvdb_id.and_then(whole) {
        body.insert(String::from("tvdbId"), Value::from(tvdb));
    }
    body.insert(String::from("is4k"), Value::Bool(false));
    let settings = job.current_settings().await?;
    let outcome = autorequest::create(
        Arc::clone(&job.state),
        settings,
        user_id,
        Value::Object(body),
    )
    .await?;
    match outcome {
        AutoRequest::Created => tracing::info!(
            label = "Watchlist Sync",
            user_id,
            media_title = %title,
            "Created media request from user's Plex Watchlist"
        ),
        AutoRequest::Refused {
            status: 403,
            message,
        } if message == "This media is blocklisted." => {}
        AutoRequest::Refused {
            status: 202 | 403 | 409,
            message,
        } => tracing::debug!(
            label = "Watchlist Sync",
            user_id,
            media_title = %title,
            error_message = %message,
            "Failed to create media request from watchlist"
        ),
        AutoRequest::Refused { message, .. } => tracing::error!(
            label = "Watchlist Sync",
            user_id,
            media_title = %title,
            error_message = %message,
            "Failed to create media request from watchlist"
        ),
        AutoRequest::Unported(why) => tracing::warn!(
            label = "Watchlist Sync",
            user_id,
            media_title = %title,
            "Skipped a watchlist request: {why}"
        ),
    }
    Ok(())
}

/// `Media.getRelatedMedia(user, items)`: the stored titles; nothing when
/// the lookup fails (Node logs and goes on).
async fn related_media(job: &JobCtx, ids: &[i64]) -> Vec<MediaRow> {
    if ids.is_empty() {
        return Vec::new();
    }
    let list = ids
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let load = async {
        let sql = format!(
            r#"SELECT CAST("id" AS BIGINT) AS "id" FROM "media" WHERE "tmdbId" IN ({list})"#
        );
        let rows = job.state.db.rows(&sql, &[]).await?;
        let media: Vec<i64> = rows.iter().filter_map(|r| int(r, "id")).collect();
        job.state.db.media_by_ids(&media, false).await
    };
    load.await.unwrap_or_else(|e| {
        tracing::error!("Something went wrong loading related media: {e:#}");
        Vec::new()
    })
}

/// The `mediaType`, `tmdbId` and copy of the user's earlier auto-requests
/// whose copy isn't deleted.
pub(crate) async fn auto_requested(
    db: &Db,
    user_id: i64,
    ids: &[i64],
) -> Result<Vec<(String, i64, Slot)>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let list = ids
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let rows = db
        .rows(
            &format!(
                r#"SELECT m."mediaType" AS "mediaType", CAST(m."tmdbId" AS BIGINT) AS "tmdbId", CAST({} AS BIGINT) AS "status", r."isServiceRequest" AS "service", CAST(r."serverId" AS BIGINT) AS "server" FROM "media_request" r LEFT JOIN "media" m ON m."id" = r."mediaId" WHERE r."requestedById" = ?1 AND r."isAutoRequest" = ?2 AND m."tmdbId" IN ({list})"#,
                crate::db::requested_copy_status("r")
            ),
            &[Bind::Int(user_id), Bind::Bool(true)],
        )
        .await?;
    Ok(rows
        .iter()
        .filter(|r| int(r, "status") != Some(DELETED))
        .filter_map(|r| {
            let slot = if boolean(r, "service") {
                Slot::Service(int(r, "server")?)
            } else {
                Slot::Standard
            };
            Some((text(r, "mediaType")?, int(r, "tmdbId")?, slot))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_compare_like_numbers() {
        assert_eq!(whole(603.0), Some(603), "whole");
        assert_eq!(whole(f64::NAN), None, "NaN matches nothing");
        assert_eq!(whole(1.5), None, "fractions");
    }

    #[test]
    fn plex_types() {
        let item = |kind: &str| Item {
            rating_key: None,
            tmdb_id: 1.0,
            tvdb_id: None,
            title: None,
            kind: Some(json!(kind)),
        };
        assert_eq!(media_type(&item("show")), "tv", "shows");
        assert_eq!(media_type(&item("movie")), "movie", "movies");
        assert_eq!(media_type(&item("episode")), "movie", "anything else");
    }

    #[test]
    fn permissions() {
        assert!(has_any(ADMIN, AUTO_REQUEST), "admins");
        assert!(
            has_any(AUTO_REQUEST_TV, AUTO_REQUEST | AUTO_REQUEST_TV),
            "any bit"
        );
        assert!(!has_any(0, AUTO_REQUEST), "none");
    }

    #[tokio::test]
    async fn an_item_is_requested_while_one_of_the_users_copies_lacks_it() -> Result<()> {
        let scratch = crate::dbtx::scratch::sqlite("watchlist-targets").await?;
        crate::dbtx::scratch::run(
            &scratch.db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar") VALUES (1, 'a', ''), (2, 'b', '')"#,
                // 11: the original. 12: blocklisted. 13: a series, partly
                // there. 14: both copies. 15: nothing.
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (1, 'movie', 11, 5), (2, 'movie', 12, 6), (3, 'tv', 13, 4), (4, 'movie', 14, 5), (5, 'movie', 15, 1)"#,
                r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status") VALUES (4, 1, 5), (3, 1, 5)"#,
                r#"INSERT INTO "media_request" ("status", "type", "mediaId", "requestedById", "isAutoRequest", "isServiceRequest", "serverId") VALUES
                    (3, 'movie', 5, 1, true, true, 1), (1, 'movie', 1, 2, true, true, 1), (3, 'movie', 1, 1, false, true, 1)"#,
            ],
        )
        .await?;
        let dir = std::env::temp_dir().join(format!("foreseerr-watchlist-{}", std::process::id()));
        let state = Arc::new(crate::state::AppState::for_tests(scratch.db.clone(), &dir)?);
        let settings = crate::settings::Settings::from_file_value(json!({}), None)?;
        let job = JobCtx::new(state, Arc::new(settings));
        let ids = [11, 12, 13, 14, 15];
        let known = related_media(&job, &ids).await;
        let auto = auto_requested(&scratch.db, 1, &ids).await?;
        let dub = Slot::Service(1);
        assert_eq!(auto, [(String::from("movie"), 15, dub)], "user 1's own");
        let standard = [Slot::Standard];
        let both = [Slot::Standard, dub];
        for (kind, id, expected) in [
            // For the standard copy, the dub, and both.
            ("movie", 11, [false, true, true]),
            ("movie", 12, [false, false, false]),
            ("tv", 13, [true, false, true]),
            ("movie", 14, [false, false, false]),
            // Asked for by an earlier sync, and declined.
            ("movie", 15, [true, false, true]),
            ("movie", 99, [true, true, true]),
        ] {
            let of = |targets: &[Slot]| wanted(Some(id), kind, targets, &known, &auto);
            assert_eq!(
                [of(&standard), of(&[dub]), of(&both)],
                expected,
                "{kind} {id}"
            );
        }
        Ok(())
    }
}
