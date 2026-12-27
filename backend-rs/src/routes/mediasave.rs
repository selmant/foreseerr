//! `mediaRepository.save(media)` for a loaded `Media` a handler changed.
//!
//! The writes `TypeORM` computes (new seasons inserted, changed columns
//! updated with `updatedAt`) wrapped in `MediaSubscriber`'s `beforeUpdate`
//! and `afterUpdate`. Those complete pending requests when a title becomes
//! available, and the approved or failed ones whose titles or seasons are
//! now available or deleted; the request saves go through
//! `crate::lifecycle`, which runs the request hooks and notifications.

use std::sync::Arc;

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use crate::db::{Bind, Db, MediaRow, SeasonRequestRow, SeasonRow};
use crate::dbtx::Exec;
use crate::jobs::syncutil::Tx;
use crate::lifecycle::{Entity, Lc, APPROVED, COMPLETED, FAILED, PENDING};
use crate::serviceslot::{ServiceStatusRow, Slot};

/// `MediaStatus` values.
pub(super) const M_PARTIAL: i64 = 4;
pub(super) const M_AVAILABLE: i64 = 5;
pub(super) const M_DELETED: i64 = 7;

/// A loaded media row and the same row after the handler's changes.
///
/// New seasons sit at the end of `after.seasons` with id 0; `fresh` says which
/// status column the handler set on each (it decides their key order).
#[derive(Debug, Clone)]
pub struct MediaEdit {
    pub before: MediaRow,
    pub after: MediaRow,
    pub fresh: Vec<FreshSeason>,
}

/// A season the handler created: its index in `after.seasons` and whether
/// `status4k` (rather than `status`) was the column it set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreshSeason {
    pub index: usize,
    pub four_k: bool,
}

impl MediaEdit {
    #[must_use]
    pub fn new(row: MediaRow) -> Self {
        Self {
            before: row.clone(),
            after: row,
            fresh: Vec::new(),
        }
    }

    /// Set a season's status column, creating the season
    /// (`seasonRepository.create({ seasonNumber })`) when the media has
    /// none with this number.
    pub(super) fn set_season_status(&mut self, number: i64, four_k: bool, status: i64) {
        let season = if let Some(season) = self
            .after
            .seasons
            .iter_mut()
            .find(|s| s.season_number == number)
        {
            season
        } else {
            self.fresh.push(FreshSeason {
                index: self.after.seasons.len(),
                four_k,
            });
            self.after.seasons.push(SeasonRow {
                id: 0,
                season_number: number,
                status: 1,
                status4k: 1,
                created_at: None,
                updated_at: None,
                media_id: Some(self.after.id),
            });
            let Some(season) = self.after.seasons.last_mut() else {
                return;
            };
            season
        };
        if four_k {
            season.status4k = status;
        } else {
            season.status = status;
        }
    }
}

const fn status_of(media: &MediaRow, four_k: bool) -> i64 {
    if four_k {
        media.status4k
    } else {
        media.status
    }
}

const fn season_status(season: &SeasonRow, four_k: bool) -> i64 {
    if four_k {
        season.status4k
    } else {
        season.status
    }
}

/// The media columns a save writes because they differ from the loaded row.
fn media_changes(before: &MediaRow, after: &MediaRow) -> Vec<(&'static str, Bind)> {
    let mut out = Vec::new();
    let mut int = |col: &'static str, b: Option<i64>, a: Option<i64>| {
        if a != b {
            out.push((col, Bind::OptInt(a)));
        }
    };
    int("status", Some(before.status), Some(after.status));
    int("status4k", Some(before.status4k), Some(after.status4k));
    int("serviceId", before.service_id, after.service_id);
    int("serviceId4k", before.service_id4k, after.service_id4k);
    int(
        "externalServiceId",
        before.external_service_id,
        after.external_service_id,
    );
    int(
        "externalServiceId4k",
        before.external_service_id4k,
        after.external_service_id4k,
    );
    let mut text = |col: &'static str, b: &Option<String>, a: &Option<String>| {
        if a != b {
            out.push((col, Bind::OptText(a.clone())));
        }
    };
    text(
        "externalServiceSlug",
        &before.external_service_slug,
        &after.external_service_slug,
    );
    text(
        "externalServiceSlug4k",
        &before.external_service_slug4k,
        &after.external_service_slug4k,
    );
    text("imdbId", &before.imdb_id, &after.imdb_id);
    text(
        "lastSeasonChange",
        &before.last_season_change,
        &after.last_season_change,
    );
    text(
        "mediaAddedAt",
        &before.media_added_at,
        &after.media_added_at,
    );
    text("ratingKey", &before.rating_key, &after.rating_key);
    text("ratingKey4k", &before.rating_key4k, &after.rating_key4k);
    text(
        "plexRatingKeys",
        &before
            .plex_rating_keys
            .as_deref()
            .map(crate::db::store_plex_rating_keys),
        &after
            .plex_rating_keys
            .as_deref()
            .map(crate::db::store_plex_rating_keys),
    );
    text(
        "jellyfinMediaId",
        &before.jellyfin_media_id,
        &after.jellyfin_media_id,
    );
    text(
        "jellyfinMediaId4k",
        &before.jellyfin_media_id4k,
        &after.jellyfin_media_id4k,
    );
    out
}

/// The date columns `media_changes` compares as ISO strings.
const DATE_COLUMNS: [&str; 2] = ["lastSeasonChange", "mediaAddedAt"];

/// An ISO date as `TypeORM` writes it: `YYYY-MM-DD HH:MM:SS.SSS` on
/// `SQLite`, the ISO string (cast) on Postgres.
fn date_bind(db: &Db, bind: &Bind) -> Bind {
    match bind {
        Bind::OptText(Some(iso)) | Bind::Text(iso) if !db.is_postgres() => {
            Bind::OptText(Some(crate::clock::parse_date_millis(iso).map_or_else(
                || iso.clone(),
                |ms| crate::clock::Utc::from_unix_millis(ms).typeorm_string(),
            )))
        }
        other @ (Bind::Int(_)
        | Bind::Text(_)
        | Bind::OptInt(_)
        | Bind::OptText(_)
        | Bind::Bool(_)) => other.clone(),
    }
}

/// `resetServiceData(is4k)`: `None` clears both qualities.
pub(super) fn reset_service_data(media: &mut MediaRow, four_k: Option<bool>) {
    if four_k != Some(true) {
        media.service_id = None;
        media.external_service_id = None;
        media.external_service_slug = None;
        media.rating_key = None;
        media.jellyfin_media_id = None;
    }
    if four_k != Some(false) {
        media.service_id4k = None;
        media.external_service_id4k = None;
        media.external_service_slug4k = None;
        media.rating_key4k = None;
        media.jellyfin_media_id4k = None;
    }
    if four_k.is_none() {
        media.plex_rating_keys = None;
    }
}

/// The save, hooks included. Afterwards `edit.after` holds what the
/// entity holds in Node: the reloaded `updatedAt` values and the new
/// seasons' ids and defaults.
///
/// The media and season writes are one transaction. The subscriber's
/// request saves are their own (each one transactional) before and after
/// it rather than nested in it as in Node: they call out to Radarr and
/// Sonarr, which no transaction should wait on.
///
/// # Errors
///
/// Database errors.
pub async fn save(lc: &Lc, edit: &mut MediaEdit) -> Result<()> {
    save_with_orphans(lc, edit, &[]).await
}

/// [`save`] for an entity whose `seasons` lack some stored seasons
/// (`orphans`, by id): `TypeORM`'s orphan handling sets their `mediaId` to
/// null in the same save, before `afterUpdate`.
///
/// # Errors
///
/// Database errors.
pub async fn save_with_orphans(lc: &Lc, edit: &mut MediaEdit, orphans: &[i64]) -> Result<()> {
    let changes = media_changes(&edit.before, &edit.after);
    let media_changed = !changes.is_empty();
    let db_seasons = if media_changed {
        before_update(lc, edit).await?
    } else {
        Vec::new()
    };
    write(&lc.state.db, edit, &changes, orphans).await?;
    if media_changed {
        after_update(lc, edit, &db_seasons).await;
    }
    Ok(())
}

/// The inserts, updates and orphan detaches in one transaction, as the
/// save runs them, then the values `TypeORM` reads back.
async fn write(
    db: &Db,
    edit: &mut MediaEdit,
    changes: &[(&'static str, Bind)],
    orphans: &[i64],
) -> Result<()> {
    let mut tx = Tx::begin(db).await?;
    let touched = write_rows(&mut Exec::Tx(&mut tx), db, edit, changes, orphans).await?;
    tx.commit().await?;
    if changes.is_empty() && touched.is_empty() {
        return Ok(());
    }
    let media_id = edit.after.id;
    let Some(fresh_row) = db.media_by_ids(&[media_id], true).await?.pop() else {
        return Ok(());
    };
    if !changes.is_empty() {
        edit.after.updated_at.clone_from(&fresh_row.updated_at);
    }
    for season in &mut edit.after.seasons {
        if !touched.contains(&season.id) {
            continue;
        }
        if let Some(stored) = fresh_row.seasons.iter().find(|s| s.id == season.id) {
            season.updated_at.clone_from(&stored.updated_at);
            if season.created_at.is_none() {
                season.created_at.clone_from(&stored.created_at);
                season.status = stored.status;
                season.status4k = stored.status4k;
            }
        }
    }
    Ok(())
}

/// The statements of [`write`]; the ids of the seasons inserted or
/// updated. `db` only says which dialect the dates are bound for.
async fn write_rows(
    exec: &mut Exec<'_>,
    db: &Db,
    edit: &mut MediaEdit,
    changes: &[(&'static str, Bind)],
    orphans: &[i64],
) -> Result<Vec<i64>> {
    let media_id = edit.after.id;
    for fresh in &edit.fresh {
        let Some(season) = edit.after.seasons.get_mut(fresh.index) else {
            continue;
        };
        let id = exec
            .scalar(
                r#"INSERT INTO "season" ("seasonNumber", "status", "status4k", "mediaId") VALUES (?1, ?2, ?3, ?4) RETURNING CAST("id" AS BIGINT)"#,
                &[
                    Bind::Int(season.season_number),
                    Bind::Int(season.status),
                    Bind::Int(season.status4k),
                    Bind::Int(media_id),
                ],
            )
            .await
            .context("inserting a season")?;
        season.id = id;
    }
    if !changes.is_empty() {
        let mut sets = Vec::new();
        let mut binds = Vec::new();
        for (col, bind) in changes {
            if DATE_COLUMNS.contains(col) {
                binds.push(date_bind(db, bind));
                sets.push(if db.is_postgres() {
                    format!(r#""{col}" = CAST(?{} AS timestamptz)"#, binds.len())
                } else {
                    format!(r#""{col}" = ?{}"#, binds.len())
                });
                continue;
            }
            binds.push(bind.clone());
            sets.push(format!(r#""{col}" = ?{}"#, binds.len()));
        }
        binds.push(Bind::Int(media_id));
        let sql = format!(
            r#"UPDATE "media" SET {}, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?{}"#,
            sets.join(", "),
            binds.len()
        );
        exec.execute(&sql, &binds).await.context("updating media")?;
    }
    let mut touched: Vec<i64> = edit
        .fresh
        .iter()
        .filter_map(|f| edit.after.seasons.get(f.index).map(|s| s.id))
        .collect();
    for season in &edit.after.seasons {
        let Some(old) = edit.before.seasons.iter().find(|s| s.id == season.id) else {
            continue;
        };
        let mut sets = Vec::new();
        let mut binds = Vec::new();
        if old.status != season.status {
            binds.push(Bind::Int(season.status));
            sets.push(format!(r#""status" = ?{}"#, binds.len()));
        }
        if old.status4k != season.status4k {
            binds.push(Bind::Int(season.status4k));
            sets.push(format!(r#""status4k" = ?{}"#, binds.len()));
        }
        if sets.is_empty() {
            continue;
        }
        binds.push(Bind::Int(season.id));
        let sql = format!(
            r#"UPDATE "season" SET {}, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?{}"#,
            sets.join(", "),
            binds.len()
        );
        exec.execute(&sql, &binds)
            .await
            .context("updating a season")?;
        touched.push(season.id);
    }
    for id in orphans {
        exec.execute(
            r#"UPDATE "season" SET "mediaId" = NULL, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?1"#,
            &[Bind::Int(*id)],
        )
        .await
        .context("detaching a season")?;
    }
    Ok(touched)
}

/// The ids of a media's requests matching `filter` (SQL over `r`), in
/// table order, loaded with their relations before any of them is saved.
async fn load_requests(
    lc: &Lc,
    media_id: i64,
    filter: &str,
    binds: Vec<Bind>,
) -> Result<Vec<Entity>> {
    let mut all = vec![Bind::Int(media_id)];
    all.extend(binds);
    let rows = lc
        .state
        .db
        .rows(
            &format!(
                r#"SELECT CAST(r."id" AS BIGINT) AS "id" FROM "media_request" r WHERE r."mediaId" = ?1{filter} ORDER BY r."id" ASC"#
            ),
            &all,
        )
        .await?;
    let mut out = Vec::new();
    for row in rows {
        if let Some(id) = row.get("id").and_then(Value::as_i64) {
            if let Some(entity) = lc.load(id).await? {
                out.push(entity);
            }
        }
    }
    Ok(out)
}

/// `beforeUpdate`: the seasons as stored, which `afterUpdate` compares
/// against.
async fn before_update(lc: &Lc, edit: &MediaEdit) -> Result<Vec<SeasonRow>> {
    Ok(lc
        .state
        .db
        .media_by_ids(&[edit.after.id], true)
        .await?
        .pop()
        .map(|m| m.seasons)
        .unwrap_or_default())
}

/// `completePendingRequests`: the pending requests of a title that turned
/// available are done, seasons and selected episodes and all. Not
/// approved, which would send them to Radarr or Sonarr. Those for a labelled
/// server's copy stay: this one arriving says nothing about it.
async fn complete_pending(lc: &Lc, media_id: i64, four_k: bool) -> Result<()> {
    let pending = load_requests(
        lc,
        media_id,
        &format!(
            r#" AND r."status" = ?2 AND {}"#,
            Slot::quality(four_k).sql("r")
        ),
        vec![Bind::Int(PENDING)],
    )
    .await?;
    for mut entity in pending {
        // Declined or approved since the selection: no longer ours to close.
        if entity.row.status != PENDING {
            continue;
        }
        entity.row.status = COMPLETED;
        for season in &mut entity.row.seasons {
            season.status = COMPLETED;
        }
        for episode in &mut entity.row.episodes {
            episode.status = COMPLETED;
        }
        lc.save(&mut entity).await?;
    }
    Ok(())
}

/// `afterUpdate`.
async fn after_update(lc: &Lc, edit: &MediaEdit, db_seasons: &[SeasonRow]) {
    // After the write, so the request hooks read the media as available.
    // Upstream only looks at pending → available; a title that got there
    // through processing or partly available would keep its pending
    // requests open forever, so any turn to available counts.
    for four_k in [false, true] {
        if status_of(&edit.after, four_k) == M_AVAILABLE
            && status_of(&edit.before, four_k) != M_AVAILABLE
        {
            if let Err(e) = complete_pending(lc, edit.after.id, four_k).await {
                tracing::error!(
                    "Error while completing pending requests in afterUpdate subscriber: {e:#}"
                );
            }
        }
    }
    let tv = edit.after.media_type == "tv";
    for four_k in [false, true] {
        let changed = status_of(&edit.after, four_k) != status_of(&edit.before, four_k);
        let seasons_changed = edit.after.seasons.iter().enumerate().any(|(i, s)| {
            Some(season_status(s, four_k)) != db_seasons.get(i).map(|p| season_status(p, four_k))
        });
        if (changed || (tv && seasons_changed))
            && matches!(
                status_of(&edit.after, four_k),
                M_PARTIAL | M_AVAILABLE | M_DELETED
            )
        {
            if let Err(e) = complete_related(lc, edit, db_seasons, four_k).await {
                tracing::error!(
                    "Error while updating related requests in afterUpdate subscriber: {e:#}"
                );
            }
        }
    }
}

/// `updateRelatedMediaRequest`.
async fn complete_related(
    lc: &Lc,
    edit: &MediaEdit,
    db_seasons: &[SeasonRow],
    four_k: bool,
) -> Result<()> {
    let entities = load_requests(
        lc,
        edit.after.id,
        &format!(
            r#" AND r."status" IN (?2, ?3) AND {}"#,
            Slot::quality(four_k).sql("r")
        ),
        vec![Bind::Int(APPROVED), Bind::Int(FAILED)],
    )
    .await?;
    let mut completed = Vec::new();
    for mut entity in entities {
        let key = entity.row.is4k;
        let mut should_complete = false;
        if matches!(status_of(&edit.after, key), M_AVAILABLE | M_DELETED)
            && edit.after.media_type == "movie"
        {
            should_complete = true;
        } else if edit.after.media_type == "tv" {
            if !entity.row.episodes.is_empty() {
                continue;
            }
            let (all_ready, seasons_touched) = settle_seasons(
                &mut entity.row.seasons,
                &edit.after.seasons,
                db_seasons,
                key,
            );
            should_complete = all_ready;
            if !should_complete && seasons_touched {
                lc.save(&mut entity).await?;
            }
        }
        if should_complete {
            entity.row.status = COMPLETED;
            completed.push(entity);
        }
    }
    for mut entity in completed {
        lc.save(&mut entity).await?;
    }
    Ok(())
}

/// Complete the open requests that a labelled server's copy of `media`
/// answers, now that it is as in `row` (already saved).
///
/// As for the other copies, one that is only partly there marks the seasons
/// that came in for the requests approved so far. A season marked that way
/// stays answered: that server losing it later doesn't keep the request
/// waiting for it again.
///
/// # Errors
///
/// Database errors.
pub async fn settle_service(lc: &Lc, media: &MediaRow, row: &ServiceStatusRow) -> Result<()> {
    let guard = super::requestcreate::REQUEST_LOCK.lock().await;
    // The scan holds the server write guard through this save. Use the
    // persisted copy, never a pre-removal snapshot.
    let current = lc.state.db.media_by_ids(&[media.id], false).await?.pop();
    let Some(row) = current.as_ref().and_then(|m| m.service(row.service_id)) else {
        return Ok(());
    };
    let open = load_requests(
        lc,
        media.id,
        &format!(
            r#" AND r."status" IN (?2, ?3, ?4) AND {}"#,
            Slot::Service(row.service_id).sql("r")
        ),
        vec![Bind::Int(PENDING), Bind::Int(APPROVED), Bind::Int(FAILED)],
    )
    .await?;
    let mut updates = Vec::new();
    for mut entity in open {
        let (ready, touched) = if media.media_type == "movie" {
            (row.status == M_AVAILABLE, false)
        } else if entity.row.seasons.is_empty() {
            continue;
        } else {
            let mut statuses = row.season_statuses.clone();
            for season in &entity.row.seasons {
                if season.status == COMPLETED {
                    statuses.insert(season.season_number, M_AVAILABLE);
                }
            }
            let seasons: Vec<SeasonRow> = statuses
                .into_iter()
                .map(|(season_number, status)| SeasonRow {
                    season_number,
                    status,
                    ..SeasonRow::default()
                })
                .collect();
            settle_seasons(&mut entity.row.seasons, &seasons, &[], false)
        };
        if ready {
            entity.row.status = COMPLETED;
        } else if !(touched && entity.row.status == APPROVED) {
            continue;
        }
        updates.push(entity);
    }
    if !updates.is_empty() {
        let changed = lc.write_all(&mut updates).await?;
        // Parent status hooks acquire REQUEST_LOCK themselves.
        drop(guard);
        lc.after_updates(&mut updates, &changed).await;
    }
    Ok(())
}

/// A labelled server's copy of a title was removed (its row says so
/// already): the approved and failed requests for it are done, as a
/// removal of the other copies leaves theirs.
///
/// # Errors
///
/// Database errors.
pub(super) async fn complete_removed(lc: &Lc, media_id: i64, server_id: i64) -> Result<()> {
    let guard = super::requestcreate::REQUEST_LOCK.lock().await;
    let mut entities = load_requests(
        lc,
        media_id,
        &format!(
            r#" AND r."status" IN (?2, ?3) AND {}"#,
            Slot::Service(server_id).sql("r")
        ),
        vec![Bind::Int(APPROVED), Bind::Int(FAILED)],
    )
    .await?;
    for entity in &mut entities {
        entity.row.status = COMPLETED;
        for season in &mut entity.row.seasons {
            season.status = COMPLETED;
        }
    }
    if !entities.is_empty() {
        let changed = lc.write_all(&mut entities).await?;
        drop(guard);
        lc.after_updates(&mut entities, &changed).await;
    }
    Ok(())
}

/// The requested seasons of a TV request after a media save (`after`, the
/// seasons as stored `before`): each one now available or deleted turns
/// `COMPLETED`. Whether the request is ready to complete, and whether a
/// season turned `COMPLETED`.
///
/// A `FAILED` season is one the episode order the series uses in Sonarr
/// leaves out entirely: it can't be downloaded, so it doesn't keep the
/// request open, though a request of nothing but those doesn't complete.
fn settle_seasons(
    requested: &mut [SeasonRequestRow],
    after: &[SeasonRow],
    before: &[SeasonRow],
    key: bool,
) -> (bool, bool) {
    let all_failed = !requested.is_empty() && requested.iter().all(|s| s.status == FAILED);
    let mut all_ready = !all_failed;
    let mut touched = false;
    for request_season in requested.iter_mut().filter(|s| s.status != FAILED) {
        let Some(current) = after
            .iter()
            .find(|s| s.season_number == request_season.season_number)
        else {
            all_ready = false;
            continue;
        };
        let previous = before
            .iter()
            .find(|s| s.season_number == request_season.season_number)
            .map(|s| season_status(s, key));
        let now = season_status(current, key);
        let status_changed = Some(now) != previous;
        if (status_changed || request_season.status == COMPLETED)
            && matches!(now, M_AVAILABLE | M_DELETED)
        {
            if request_season.status != COMPLETED {
                touched = true;
            }
            request_season.status = COMPLETED;
        } else {
            all_ready = false;
        }
    }
    (all_ready, touched)
}

/// The media as `res.json` prints the saved entity: loaded seasons in
/// column order, created ones in the order their properties were set.
pub(super) fn saved_json(
    edit: &MediaEdit,
    settings: &crate::settings::Settings,
    downloads: &crate::downloads::Downloads,
) -> Value {
    let mut json = crate::media::media_json(&edit.after, settings, downloads, true);
    let seasons: Vec<Value> = edit
        .after
        .seasons
        .iter()
        .enumerate()
        .map(|(i, season)| {
            edit.fresh.iter().find(|f| f.index == i).map_or_else(
                || crate::media::season_json(season),
                |f| fresh_season_json(season, f.four_k),
            )
        })
        .collect();
    if let Some(obj) = json.as_object_mut() {
        obj.insert(String::from("seasons"), Value::Array(seasons));
    }
    json
}

/// A season created by `seasonRepository.create({ seasonNumber })`, its
/// status set, then merged with the inserted id and the defaults read back.
fn fresh_season_json(season: &SeasonRow, four_k: bool) -> Value {
    let text = |v: &Option<String>| v.as_deref().map_or(Value::Null, Value::from);
    let mut out = Map::new();
    out.insert(
        String::from("seasonNumber"),
        Value::from(season.season_number),
    );
    let (first, second) = if four_k {
        (("status4k", season.status4k), ("status", season.status))
    } else {
        (("status", season.status), ("status4k", season.status4k))
    };
    out.insert(first.0.to_owned(), Value::from(first.1));
    out.insert(String::from("id"), Value::from(season.id));
    out.insert(second.0.to_owned(), Value::from(second.1));
    out.insert(String::from("createdAt"), text(&season.created_at));
    out.insert(String::from("updatedAt"), text(&season.updated_at));
    Value::Object(out)
}

/// The lifecycle handle for a request.
pub(super) fn lc_of(ctx: &super::Ready<'_>) -> Lc {
    Lc {
        state: Arc::clone(&ctx.shared),
        settings: Arc::clone(&ctx.settings),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    use crate::dbtx::scratch::{self, ints, PENDING_SEASON_ONE};

    /// `MediaStatus.PENDING`.
    const M_PENDING: i64 = 2;

    #[test]
    fn only_a_full_reset_clears_the_plex_keys() {
        let keys = Some(vec![String::from("a"), String::from("b")]);
        let mut media = MediaRow {
            rating_key: Some(String::from("a")),
            rating_key4k: Some(String::from("b")),
            plex_rating_keys: keys.clone(),
            ..MediaRow::default()
        };
        reset_service_data(&mut media, Some(true));
        assert_eq!(media.rating_key4k, None, "4K link cleared");
        assert_eq!(media.plex_rating_keys, keys, "4K reset keeps the keys");
        reset_service_data(&mut media, Some(false));
        assert_eq!(media.plex_rating_keys, keys, "standard reset keeps them");
        reset_service_data(&mut media, None);
        assert_eq!(media.plex_rating_keys, None, "a full reset clears them");
        assert_eq!(
            media_changes(
                &MediaRow::default(),
                &MediaRow {
                    plex_rating_keys: Some(vec![String::from("a")]),
                    ..MediaRow::default()
                }
            ),
            vec![(
                "plexRatingKeys",
                Bind::OptText(Some(String::from(r#"["a"]"#)))
            )],
            "saved as JSON"
        );
    }

    #[test]
    fn seasons_out_of_reach_dont_hold_requests_open() {
        let media_season = |number: i64, status: i64| SeasonRow {
            season_number: number,
            status,
            ..SeasonRow::default()
        };
        let requested = |list: &[(i64, i64)]| -> Vec<SeasonRequestRow> {
            list.iter()
                .map(|&(number, status)| SeasonRequestRow {
                    season_number: number,
                    status,
                    ..SeasonRequestRow::default()
                })
                .collect()
        };
        let before = [media_season(2, 3), media_season(22, 1)];
        let after = [media_season(2, M_AVAILABLE), media_season(22, 1)];
        let mut partly = requested(&[(2, APPROVED), (22, FAILED)]);
        assert_eq!(
            settle_seasons(&mut partly, &after, &before, false),
            (true, true),
            "aired season 2 came in; the season the order leaves out doesn't count"
        );
        assert_eq!(
            partly.iter().map(|s| s.status).collect::<Vec<_>>(),
            vec![COMPLETED, FAILED],
            "the left-out season stays failed"
        );
        let mut waiting = requested(&[(2, APPROVED), (22, APPROVED)]);
        assert_eq!(
            settle_seasons(&mut waiting, &after, &before, false),
            (false, true),
            "a season that can still come holds it open"
        );
        let mut none = requested(&[(22, FAILED)]);
        assert_eq!(
            settle_seasons(&mut none, &after, &before, false),
            (false, false),
            "nothing Sonarr can download doesn't complete"
        );
        assert_eq!(
            settle_seasons(&mut [], &after, &before, false),
            (true, false),
            "no seasons, as before"
        );
    }

    #[test]
    fn fresh_seasons_and_resets() {
        let mut edit = MediaEdit::new(MediaRow {
            id: 3,
            media_type: String::from("tv"),
            seasons: vec![SeasonRow {
                id: 9,
                season_number: 1,
                status: 1,
                status4k: 1,
                ..SeasonRow::default()
            }],
            service_id: Some(1),
            rating_key4k: Some(String::from("k")),
            ..MediaRow::default()
        });
        edit.set_season_status(1, false, M_AVAILABLE);
        edit.set_season_status(2, true, M_AVAILABLE);
        assert_eq!(edit.after.seasons.len(), 2, "one season created");
        assert_eq!(
            edit.fresh,
            vec![FreshSeason {
                index: 1,
                four_k: true
            }],
            "the created season"
        );
        let json = edit
            .after
            .seasons
            .last()
            .map(|s| fresh_season_json(s, true))
            .unwrap_or_default();
        let keys: Vec<&String> = json
            .as_object()
            .map(|o| o.keys().collect())
            .unwrap_or_default();
        assert_eq!(
            keys,
            [
                "seasonNumber",
                "status4k",
                "id",
                "status",
                "createdAt",
                "updatedAt"
            ],
            "set order, then the merged values"
        );
        reset_service_data(&mut edit.after, Some(false));
        assert_eq!(edit.after.service_id, None, "regular cleared");
        assert_eq!(edit.after.rating_key4k.as_deref(), Some("k"), "4k kept");
        let changes = media_changes(&edit.before, &edit.after);
        assert_eq!(changes.len(), 1, "only serviceId changed");
    }

    // Ported from seerr-team/seerr#3659.
    #[tokio::test]
    async fn pending_requests_complete_when_the_title_turns_available() -> Result<()> {
        let scratch = scratch::sqlite("mediasave-pending").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-mediasave-pending-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), "{}")?;
        let lc = Lc {
            state: Arc::new(crate::state::AppState::for_tests(db.clone(), &dir)?),
            settings: Arc::new(crate::settings::Settings::from_file_value(
                serde_json::json!({}),
                None,
            )?),
        };
        crate::tmdb::remember_title_for_tests(
            "tv",
            1399,
            "en",
            serde_json::json!({"name": "Show", "first_air_date": "2011-04-17"}),
        );
        let media = db
            .media_by_ids(&[1], true)
            .await?
            .pop()
            .context("media 1")?;
        let mut edit = MediaEdit::new(media);
        edit.after.status = M_AVAILABLE;
        edit.set_season_status(1, false, M_AVAILABLE);
        save(&lc, &mut edit).await?;
        let request = r#"SELECT "status" FROM "media_request" WHERE "id" = 1"#;
        assert_eq!(
            ints(db, request).await?,
            [COMPLETED],
            "completed, not approved and sent to Sonarr"
        );
        let seasons = r#"SELECT "status" FROM "season_request" WHERE "requestId" = 1"#;
        assert_eq!(ints(db, seasons).await?, [COMPLETED], "with its season");

        // Through partly available rather than straight from pending.
        scratch::run(
            db,
            &[
                r#"UPDATE "media_request" SET "status" = 1 WHERE "id" = 1"#,
                r#"UPDATE "season_request" SET "status" = 1 WHERE "requestId" = 1"#,
                r#"UPDATE "media" SET "status" = 4 WHERE "id" = 1"#,
            ],
        )
        .await?;
        let media = db
            .media_by_ids(&[1], true)
            .await?
            .pop()
            .context("media 1")?;
        let mut edit = MediaEdit::new(media);
        edit.after.status = M_AVAILABLE;
        save(&lc, &mut edit).await?;
        assert_eq!(
            ints(db, request).await?,
            [COMPLETED],
            "partly available to available"
        );
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_media_update_keeps_no_new_season() -> Result<()> {
        let scratch = scratch::sqlite("mediasave").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[r#"CREATE TRIGGER "refuse_media" BEFORE UPDATE ON "media" BEGIN SELECT RAISE(ABORT, 'media update refused'); END"#],
        )
        .await?;
        let media = db
            .media_by_ids(&[1], true)
            .await?
            .pop()
            .context("media 1")?;
        let mut edit = MediaEdit::new(media);
        edit.after.status = M_PARTIAL;
        edit.set_season_status(1, false, M_AVAILABLE);
        edit.set_season_status(2, false, M_AVAILABLE);
        let changes = media_changes(&edit.before, &edit.after);
        assert!(
            write(db, &mut edit.clone(), &changes, &[]).await.is_err(),
            "the media update fails"
        );
        let seasons =
            r#"SELECT "status" FROM "season" WHERE "mediaId" = 1 ORDER BY "seasonNumber""#;
        assert_eq!(ints(db, seasons).await?, [M_PENDING], "nothing written");

        scratch::run(db, &[r#"DROP TRIGGER "refuse_media""#]).await?;
        write(db, &mut edit, &changes, &[]).await?;
        assert_eq!(
            ints(db, seasons).await?,
            [M_AVAILABLE, M_AVAILABLE],
            "both seasons"
        );
        let status = r#"SELECT "status" FROM "media" WHERE "id" = 1"#;
        assert_eq!(ints(db, status).await?, [M_PARTIAL], "and the media");
        Ok(())
    }

    #[tokio::test]
    async fn the_default_copy_arriving_leaves_service_requests_open() -> Result<()> {
        let scratch = scratch::sqlite("mediasave-service").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(db, &scratch::SERVICE_SEASON_ONE).await?;
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-mediasave-service-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), "{}")?;
        let lc = Lc {
            state: Arc::new(crate::state::AppState::for_tests(db.clone(), &dir)?),
            settings: Arc::new(crate::settings::Settings::from_file_value(
                serde_json::json!({}),
                None,
            )?),
        };
        crate::tmdb::remember_title_for_tests(
            "tv",
            1399,
            "en",
            serde_json::json!({"name": "Show", "first_air_date": "2011-04-17"}),
        );
        let requests = r#"SELECT "status" FROM "media_request" ORDER BY "id""#;
        let seasons = r#"SELECT "status" FROM "season_request" ORDER BY "requestId""#;
        // Pending requests, then approved and failed ones: the two ways a
        // save completes requests.
        for open in [PENDING, APPROVED, FAILED] {
            for sql in [
                format!(r#"UPDATE "media_request" SET "status" = {open}"#),
                format!(
                    r#"UPDATE "season_request" SET "status" = {}"#,
                    open.min(APPROVED)
                ),
                String::from(r#"UPDATE "media" SET "status" = 3"#),
                String::from(r#"UPDATE "season" SET "status" = 3"#),
            ] {
                db.execute(&sql, &[]).await?;
            }
            let media = db
                .media_by_ids(&[1], true)
                .await?
                .pop()
                .context("media 1")?;
            let mut edit = MediaEdit::new(media);
            edit.after.status = M_AVAILABLE;
            edit.set_season_status(1, false, M_AVAILABLE);
            save(&lc, &mut edit).await?;
            assert_eq!(
                ints(db, requests).await?,
                [COMPLETED, open],
                "only the request for the copy that arrived, from {open}"
            );
            assert_eq!(
                ints(db, seasons).await?,
                [COMPLETED, open.min(APPROVED)],
                "and its season, from {open}"
            );
        }
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
