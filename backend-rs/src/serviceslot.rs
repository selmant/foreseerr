//! Which copy of a title a request asks for, and the status of the copies
//! on labelled servers.
//!
//! The `media` row describes the default and the 4K copy. A Radarr or Sonarr
//! entry with a version name (a *labelled* server, one with a
//! `buttonLabel`) holds another copy: its requests carry
//! `isServiceRequest`, and its status is one `media_service_status` row per
//! title. Comparing requests by [`Slot`] rather than by `is4k` keeps the
//! copies apart. Who asks for which copy is `crate::requesttargets`'.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use crate::db::{Bind, Db};
use crate::dbtx::Exec;
use crate::jobs::syncutil::Tx;
use crate::lifecycle::{APPROVED, DECLINED, FAILED, PENDING};
use crate::settings::public::truthy;
use crate::settings::Settings;

// Serialize final scan writes, file removal and retirement per server.
// Acquire this before REQUEST_LOCK. Never hold it during scan lookups.
type ServerLock = std::sync::Arc<tokio::sync::RwLock<()>>;
type ServerLocks = std::sync::Mutex<BTreeMap<(String, i64), ServerLock>>;
static SERVER_WRITES: std::sync::LazyLock<ServerLocks> = std::sync::LazyLock::new(Default::default);

pub(crate) fn server_lock(kind: &str, id: i64) -> ServerLock {
    std::sync::Arc::clone(
        crate::sync::lock(&SERVER_WRITES)
            .entry((kind.to_owned(), id))
            .or_default(),
    )
}

pub(crate) async fn write_guard(kind: &str, id: i64) -> tokio::sync::OwnedRwLockWriteGuard<()> {
    server_lock(kind, id).write_owned().await
}

/// The settings marker survives a crash between disabling the destination
/// and committing the database changes.
pub(crate) fn retirement_key(kind: &str, id: i64) -> String {
    format!("pendingRetirement-{kind}-{id}")
}

/// `MediaStatus` values.
const M_UNKNOWN: i64 = 1;
const M_PENDING: i64 = 2;
const M_PROCESSING: i64 = 3;
const M_PARTIAL: i64 = 4;
const M_AVAILABLE: i64 = 5;
const M_DELETED: i64 = 7;

/// The server id of a service request that names none. Ids start at 0, so
/// no server and no status row has it.
pub const NO_SERVER: i64 = -1;

/// The copy of a title a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    /// `media.status`: the default server's copy.
    Standard,
    /// `media.status4k`: the 4K server's copy.
    Uhd,
    /// The copy on the labelled server with this id.
    Service(i64),
}

impl Slot {
    /// The slot of the `media` columns: 4K or not.
    #[must_use]
    pub const fn quality(four_k: bool) -> Self {
        if four_k {
            Self::Uhd
        } else {
            Self::Standard
        }
    }

    /// The SQL condition that a `media_request` row, `alias` in the query,
    /// is of this slot.
    #[must_use]
    pub fn sql(self, alias: &str) -> String {
        match self {
            Self::Standard => {
                format!(r#"{alias}."isServiceRequest" = false AND {alias}."is4k" = false"#)
            }
            Self::Uhd => {
                format!(r#"{alias}."isServiceRequest" = false AND {alias}."is4k" = true"#)
            }
            Self::Service(id) => {
                format!(r#"{alias}."isServiceRequest" = true AND {alias}."serverId" = {id}"#)
            }
        }
    }
}

/// The `buttonLabel` of a Radarr or Sonarr entry, `None` when blank.
#[must_use]
pub fn button_label(server: &Value) -> Option<&str> {
    server
        .get("buttonLabel")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|label| !label.is_empty())
}

/// How a version name reads: two that differ only in case or spacing are
/// one name.
#[must_use]
pub fn reads_as(label: &str) -> String {
    let words: Vec<&str> = label.split_whitespace().collect();
    words.join(" ").to_lowercase()
}

/// Whether a Radarr or Sonarr entry holds a version of its own. The
/// default server never does: it holds the copy `media` describes.
#[must_use]
pub fn opted_in(server: &Value) -> bool {
    !truthy(server.get("isDefault")) && button_label(server).is_some()
}

/// The servers of a settings document's `section` (`/radarr` or `/sonarr`).
#[must_use]
pub fn servers_in<'a>(doc: &'a Value, section: &str) -> &'a [Value] {
    doc.pointer(section)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The servers of `settings[section]` (`/radarr` or `/sonarr`) that hold
/// the copies `media` describes: all but the labelled ones.
#[must_use]
pub fn default_servers(settings: &Settings, section: &str) -> Vec<Value> {
    servers_in(settings.data(), section)
        .iter()
        .filter(|s| !opted_in(s))
        .cloned()
        .collect()
}

/// Whether there is a labelled server at all.
#[must_use]
pub fn any_labelled(settings: &Settings) -> bool {
    ["/radarr", "/sonarr"]
        .iter()
        .any(|section| servers_in(settings.data(), section).iter().any(opted_in))
}

/// The settings section of a `mediaType`.
#[must_use]
pub fn section(media_type: &str) -> &'static str {
    if media_type == "movie" {
        "/radarr"
    } else {
        "/sonarr"
    }
}

/// What to call a server: its label, or its name without one.
#[must_use]
pub fn label(settings: &Settings, media_type: &str, server_id: i64) -> Option<String> {
    let server = settings
        .get(section(media_type))
        .and_then(Value::as_array)?
        .iter()
        .find(|s| s.get("id").and_then(Value::as_i64) == Some(server_id))?;
    button_label(server)
        .or_else(|| server.get("name").and_then(Value::as_str))
        .map(str::to_owned)
}

/// The labelled server with this id. An id alone is not enough: without its
/// label a server is one of the default or 4K ones, whose files belong to
/// another copy.
#[must_use]
pub fn labelled(servers: &[Value], id: i64) -> Option<&Value> {
    servers
        .iter()
        .find(|s| s.get("id").and_then(Value::as_i64) == Some(id) && opted_in(s))
}

/// A `media_service_status` row: a title's copy on one labelled server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceStatusRow {
    /// `serviceId`: the server.
    pub service_id: i64,
    /// `status`, a `MediaStatus`.
    pub status: i64,
    /// `externalServiceId`: the title's id on that server.
    pub external_service_id: Option<i64>,
    /// `externalServiceSlug`.
    pub external_service_slug: Option<String>,
    /// `seasonStatuses`: the `MediaStatus` of each season by TMDB season
    /// number; empty for a movie.
    pub season_statuses: BTreeMap<i64, i64>,
}

/// `seasonStatuses` as stored: a JSON object keyed by season number, NULL
/// when there are none.
fn store_seasons(seasons: &BTreeMap<i64, i64>) -> Option<String> {
    if seasons.is_empty() {
        return None;
    }
    let map: Map<String, Value> = seasons
        .iter()
        .map(|(number, status)| (number.to_string(), Value::from(*status)))
        .collect();
    Some(Value::Object(map).to_string())
}

/// The reverse of [`store_seasons`]; entries that aren't whole numbers are
/// left out.
fn parse_seasons(stored: Option<&str>) -> BTreeMap<i64, i64> {
    let map: Map<String, Value> = stored
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default();
    map.iter()
        .filter_map(|(number, status)| Some((number.parse().ok()?, status.as_i64()?)))
        .collect()
}

/// The status rows of these media (a comma-separated list of ids), each
/// with its media id, by server.
///
/// # Errors
///
/// Fails on database errors.
pub async fn of_media(exec: &mut Exec<'_>, ids: &str) -> Result<Vec<(i64, ServiceStatusRow)>> {
    let rows = exec
        .rows(
            &format!(
                r#"SELECT CAST("mediaId" AS BIGINT) AS "mediaId", CAST("serviceId" AS BIGINT) AS "serviceId", CAST("status" AS BIGINT) AS "status", CAST("externalServiceId" AS BIGINT) AS "externalServiceId", "externalServiceSlug", "seasonStatuses" FROM "media_service_status" WHERE "mediaId" IN ({ids}) ORDER BY "mediaId" ASC, "serviceId" ASC"#
            ),
            &[],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let int = |key: &str| row.get(key).and_then(Value::as_i64);
            let text = |key: &str| row.get(key).and_then(Value::as_str);
            Ok((
                int("mediaId").context("a service status without media")?,
                ServiceStatusRow {
                    service_id: int("serviceId").context("a service status without server")?,
                    status: int("status").context("a service status without status")?,
                    external_service_id: int("externalServiceId"),
                    external_service_slug: text("externalServiceSlug").map(str::to_owned),
                    season_statuses: parse_seasons(text("seasonStatuses")),
                },
            ))
        })
        .collect()
}

/// The copies on labelled servers of titles that are listed without their
/// requests; none without such a server.
///
/// Approval is what writes a status row, so a copy that is only asked for
/// has none. Here it counts as pending: a list has nothing else to tell it
/// by, and would offer the title again.
///
/// # Errors
///
/// Fails on database errors.
pub async fn of_listed(
    db: &Db,
    settings: &Settings,
    media_ids: &[i64],
) -> Result<Vec<(i64, ServiceStatusRow)>> {
    if media_ids.is_empty() || !any_labelled(settings) {
        return Ok(Vec::new());
    }
    let ids = media_ids
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let mut copies = of_media(&mut Exec::Db(db), &ids).await?;
    let pending = db
        .rows(
            &format!(
                r#"SELECT DISTINCT CAST("mediaId" AS BIGINT) AS "mediaId", CAST("serverId" AS BIGINT) AS "serverId" FROM "media_request" WHERE "isServiceRequest" = true AND "status" = {PENDING} AND "mediaId" IN ({ids}) ORDER BY 1, 2"#
            ),
            &[],
        )
        .await?;
    for row in &pending {
        let int = |key: &str| row.get(key).and_then(Value::as_i64);
        let (Some(media_id), Some(service_id)) = (int("mediaId"), int("serverId")) else {
            continue;
        };
        let known = copies
            .iter_mut()
            .find(|(media, copy)| *media == media_id && copy.service_id == service_id);
        match known {
            Some((_, copy)) if matches!(copy.status, M_UNKNOWN | M_DELETED) => {
                copy.status = M_PENDING;
            }
            Some(_) => {}
            None => copies.push((
                media_id,
                ServiceStatusRow {
                    service_id,
                    status: M_PENDING,
                    ..ServiceStatusRow::default()
                },
            )),
        }
    }
    Ok(copies)
}

/// Write a title's status on a labelled server, replacing the row it has
/// for that server.
///
/// # Errors
///
/// Fails on database errors.
pub async fn upsert(exec: &mut Exec<'_>, media_id: i64, row: &ServiceStatusRow) -> Result<()> {
    exec.execute(
        r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status", "externalServiceId", "externalServiceSlug", "seasonStatuses") VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT ("mediaId", "serviceId") DO UPDATE SET "status" = excluded."status", "externalServiceId" = excluded."externalServiceId", "externalServiceSlug" = excluded."externalServiceSlug", "seasonStatuses" = excluded."seasonStatuses", "updatedAt" = CURRENT_TIMESTAMP"#,
        &[
            Bind::Int(media_id),
            Bind::Int(row.service_id),
            Bind::Int(row.status),
            Bind::OptInt(row.external_service_id),
            Bind::OptText(row.external_service_slug.clone()),
            Bind::OptText(store_seasons(&row.season_statuses)),
        ],
    )
    .await
    .context("writing a service status")?;
    Ok(())
}

/// A request for this copy was approved, or its server took the title: the
/// row is processing, and so are the requested `seasons` of a series. What
/// is already there (partly) available stays so.
///
/// `external` is the title's id and slug on that server, once known; `None`
/// keeps the stored ones. The approval and the add it starts both write
/// here in either order, and so do two requests for different seasons, so
/// none may undo another: call it in a transaction, for which the first
/// statement holds the row (or its key) until the end.
///
/// # Errors
///
/// Fails on database errors.
pub async fn mark_processing(
    exec: &mut Exec<'_>,
    media_id: i64,
    server_id: i64,
    seasons: &[i64],
    external: Option<(Option<i64>, Option<String>)>,
) -> Result<()> {
    let (external_id, slug) = external.unwrap_or_default();
    let sql = format!(
        r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status", "externalServiceId", "externalServiceSlug") VALUES (?1, ?2, {M_PROCESSING}, ?3, ?4) ON CONFLICT ("mediaId", "serviceId") DO UPDATE SET "status" = CASE WHEN "media_service_status"."status" IN ({M_PARTIAL}, {M_AVAILABLE}) THEN "media_service_status"."status" ELSE {M_PROCESSING} END, "externalServiceId" = COALESCE(excluded."externalServiceId", "media_service_status"."externalServiceId"), "externalServiceSlug" = COALESCE(excluded."externalServiceSlug", "media_service_status"."externalServiceSlug"), "updatedAt" = CURRENT_TIMESTAMP RETURNING "seasonStatuses""#
    );
    let binds = [
        Bind::Int(media_id),
        Bind::Int(server_id),
        Bind::OptInt(external_id),
        Bind::OptText(slug),
    ];
    let stored = exec
        .rows(&sql, &binds)
        .await
        .context("marking a service status processing")?;
    if seasons.is_empty() {
        return Ok(());
    }
    let mut statuses = parse_seasons(
        stored
            .first()
            .and_then(|row| row.get("seasonStatuses"))
            .and_then(Value::as_str),
    );
    for season in seasons {
        let status = statuses.entry(*season).or_insert(M_UNKNOWN);
        if !matches!(*status, M_PARTIAL | M_AVAILABLE) {
            *status = M_PROCESSING;
        }
    }
    exec.execute(
        r#"UPDATE "media_service_status" SET "seasonStatuses" = ?1 WHERE "mediaId" = ?2 AND "serviceId" = ?3"#,
        &[
            Bind::OptText(store_seasons(&statuses)),
            Bind::Int(media_id),
            Bind::Int(server_id),
        ],
    )
    .await
    .context("marking the seasons of a service status processing")?;
    Ok(())
}

/// The statement that stops waiting for a copy nobody asks for any more,
/// `None` when nothing changes.
///
/// A processing row goes back to unknown, for a series only once none of
/// its seasons is processing after these (`seasons`) went back. The next
/// scan sets what the server still pursues.
#[must_use]
pub fn release(
    media_id: i64,
    row: &ServiceStatusRow,
    seasons: Option<&[i64]>,
) -> Option<(String, Vec<Bind>)> {
    let mut after = row.clone();
    for (number, status) in &mut after.season_statuses {
        if *status == M_PROCESSING && seasons.is_some_and(|s| s.contains(number)) {
            *status = M_UNKNOWN;
        }
    }
    let waiting = after.season_statuses.values().any(|s| *s == M_PROCESSING);
    if after.status == M_PROCESSING && !waiting {
        after.status = M_UNKNOWN;
    }
    (after != *row).then(|| {
        (
            // Only over the status it was worked out from: a scan may have
            // written a newer one.
            String::from(
                r#"UPDATE "media_service_status" SET "status" = ?1, "seasonStatuses" = ?2, "updatedAt" = CURRENT_TIMESTAMP WHERE "mediaId" = ?3 AND "serviceId" = ?4 AND "status" = ?5 AND COALESCE("seasonStatuses", '') = COALESCE(?6, '')"#,
            ),
            vec![
                Bind::Int(after.status),
                Bind::OptText(store_seasons(&after.season_statuses)),
                Bind::Int(media_id),
                Bind::Int(row.service_id),
                Bind::Int(row.status),
                Bind::OptText(store_seasons(&row.season_statuses)),
            ],
        )
    })
}

/// The title is no longer on this labelled server: what was there counts as
/// deleted, anything else as never there. A deleted row stays deleted, so a
/// second pass changes nothing.
///
/// # Errors
///
/// Fails on database errors.
pub async fn mark_gone(exec: &mut Exec<'_>, media_id: i64, server_id: i64) -> Result<()> {
    exec.execute(
        &format!(
            r#"UPDATE "media_service_status" SET "status" = CASE WHEN "status" IN ({M_PARTIAL}, {M_AVAILABLE}, {M_DELETED}) THEN {M_DELETED} ELSE {M_UNKNOWN} END, "externalServiceId" = NULL, "externalServiceSlug" = NULL, "seasonStatuses" = NULL, "updatedAt" = CURRENT_TIMESTAMP WHERE "mediaId" = ?1 AND "serviceId" = ?2"#
        ),
        &[Bind::Int(media_id), Bind::Int(server_id)],
    )
    .await
    .context("marking a service status gone")?;
    Ok(())
}

/// The highest server id the database still uses for titles of this
/// `mediaType`, -1 for none. A new server must not get an id up to it: old
/// rows would count as its own.
///
/// Only the ids of labelled servers matter to an ordinary server
/// (`for_labelled` false), which otherwise reuses ids as it always has. A
/// labelled one stays clear of every id, override rules included.
///
/// # Errors
///
/// Fails on database errors.
pub async fn highest_used_id(db: &Db, media_type: &str, for_labelled: bool) -> Result<i64> {
    let mut sources = vec![
        r#"SELECT MAX(r."serverId") AS "id" FROM "media_request" r WHERE r."isServiceRequest" = true AND r."type" = ?1"#,
        r#"SELECT MAX(s."serviceId") FROM "media_service_status" s INNER JOIN "media" m ON m."id" = s."mediaId" WHERE m."mediaType" = ?1"#,
    ];
    if for_labelled {
        sources.extend([
            r#"SELECT MAX(r."serverId") FROM "media_request" r WHERE r."type" = ?1"#,
            r#"SELECT MAX(m."serviceId") FROM "media" m WHERE m."mediaType" = ?1"#,
            r#"SELECT MAX(m."serviceId4k") FROM "media" m WHERE m."mediaType" = ?1"#,
            if media_type == "movie" {
                r#"SELECT MAX("radarrServiceId") FROM "override_rule""#
            } else {
                r#"SELECT MAX("sonarrServiceId") FROM "override_rule""#
            },
        ]);
    }
    let sql = format!(
        r#"SELECT CAST(COALESCE(MAX(u."id"), -1) AS BIGINT) FROM ({}) u"#,
        sources.join(" UNION ALL ")
    );
    db.scalar(&sql, &[Bind::Text(media_type.to_owned())])
        .await
        .context("finding the highest server id in use")
}

/// Close what a deleted labelled server leaves behind.
///
/// Nothing can answer its open requests any more (failed ones could still
/// be retried), so they and their seasons are declined, its statuses go,
/// and no user's requests go there.
///
/// # Errors
///
/// Fails on database errors, with nothing changed.
#[cfg(test)]
pub async fn retire(db: &Db, media_type: &str, server_id: i64) -> Result<()> {
    stage_retirement(db, media_type, server_id)
        .await?
        .commit()
        .await
}

/// Keep all cleanup reversible until the settings file has been replaced.
pub(crate) async fn stage_retirement(db: &Db, media_type: &str, server_id: i64) -> Result<Tx> {
    let open = format!(
        r#"SELECT r."id" FROM "media_request" r WHERE r."type" = ?1 AND r."status" IN ({PENDING}, {APPROVED}, {FAILED}) AND {}"#,
        Slot::Service(server_id).sql("r")
    );
    let mut tx = Tx::begin(db).await?;
    // The seasons first: they are found through their requests' status.
    for sql in [
        format!(
            r#"UPDATE "season_request" SET "status" = {DECLINED}, "updatedAt" = CURRENT_TIMESTAMP WHERE "requestId" IN ({open})"#
        ),
        format!(
            r#"UPDATE "media_request" SET "status" = {DECLINED}, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" IN ({open})"#
        ),
        format!(
            r#"DELETE FROM "media_service_status" WHERE "serviceId" = {server_id} AND "mediaId" IN (SELECT m."id" FROM "media" m WHERE m."mediaType" = ?1)"#
        ),
    ] {
        tx.execute(&sql, &[Bind::Text(media_type.to_owned())])
            .await
            .context("retiring a labelled server")?;
    }
    crate::requesttargets::forget_server(&mut tx, media_type, server_id).await?;
    Ok(tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    use crate::db::RequestRow;
    use crate::dbtx::scratch::{self, ints, PENDING_SEASON_ONE};

    fn request(is4k: bool, is_service_request: bool, server_id: Option<i64>) -> RequestRow {
        RequestRow {
            is4k,
            is_service_request,
            server_id,
            ..RequestRow::default()
        }
    }

    #[test]
    fn the_three_kinds_of_slot_differ() {
        let standard = request(false, false, Some(1)).slot();
        let uhd = request(true, false, Some(1)).slot();
        let service = request(false, true, Some(1)).slot();
        assert_eq!(standard, Slot::Standard, "neither flag");
        assert_eq!(uhd, Slot::Uhd, "4K");
        assert_eq!(service, Slot::Service(1), "a labelled server");
        assert_ne!(standard, uhd, "the two qualities");
        assert_ne!(standard, service, "same server id, another copy");
        assert_ne!(uhd, service, "4K and the labelled server");
        assert_ne!(service, Slot::Service(2), "two labelled servers");
        assert_eq!(
            request(false, false, None).slot(),
            standard,
            "the server of a standard request doesn't matter"
        );
        assert_eq!(
            request(true, true, Some(1)).slot(),
            service,
            "a service request goes by its server alone"
        );
        assert_eq!(
            request(false, true, None).slot(),
            Slot::Service(NO_SERVER),
            "without a server it matches none"
        );
        assert_eq!(Slot::quality(true), Slot::Uhd, "4K column");
        assert_eq!(Slot::quality(false), Slot::Standard, "standard column");
    }

    #[test]
    fn only_a_labelled_server_that_isnt_the_default_opts_in() {
        let server = |label: Value, default: bool| json!({"id": 1, "isDefault": default, "buttonLabel": label});
        assert!(opted_in(&server(json!("Dub"), false)), "labelled");
        assert!(!opted_in(&server(json!(""), false)), "blank");
        assert!(!opted_in(&server(json!("  "), false)), "whitespace");
        assert!(!opted_in(&server(Value::Null, false)), "null");
        assert!(!opted_in(&json!({"id": 1})), "no label");
        assert!(!opted_in(&server(json!("Dub"), true)), "the default");
        let servers = [json!({"id": 0, "isDefault": true}), json!({"id": 1}), {
            json!({"id": 2, "buttonLabel": "Dub"})
        }];
        let id = |id: i64| labelled(&servers, id).and_then(|s| s.get("id").cloned());
        assert_eq!(id(2), Some(json!(2)), "found by its id");
        assert_eq!(id(1), None, "an id without a label is not enough");
        assert_eq!(id(0), None, "never the default");
        assert_eq!(id(NO_SERVER), None, "no server");
    }

    #[test]
    fn labelled_servers_are_not_default_ones() -> Result<()> {
        let settings = Settings::from_file_value(
            json!({"radarr": [
                {"id": 0, "name": "Main", "isDefault": true},
                {"id": 1, "name": "Second", "buttonLabel": " Dub "},
                {"id": 2, "name": "Third", "buttonLabel": "  "},
            ]}),
            None,
        )?;
        let ids: Vec<Option<i64>> = default_servers(&settings, "/radarr")
            .iter()
            .map(|s| s.get("id").and_then(Value::as_i64))
            .collect();
        assert_eq!(ids, [Some(0), Some(2)], "all but the labelled one");
        assert!(default_servers(&settings, "/sonarr").is_empty(), "no list");
        let name = |id| label(&settings, "movie", id);
        assert_eq!(name(1).as_deref(), Some("Dub"), "its label, trimmed");
        assert_eq!(name(2).as_deref(), Some("Third"), "a blank label: its name");
        assert_eq!(name(9), None, "no such server");
        assert_eq!(label(&settings, "tv", 1), None, "a Radarr id is no Sonarr");
        Ok(())
    }

    #[tokio::test]
    async fn ids_in_use_are_found_by_media_type() -> Result<()> {
        let scratch = scratch::sqlite("serviceslot-ids").await?;
        let db = &scratch.db;
        let highest = |kind: &'static str, labelled| highest_used_id(db, kind, labelled);
        assert_eq!(highest("movie", true).await?, -1, "an empty database");
        // Each source on its own, so none can hide behind another.
        for (sql, expected) in [
            (
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "serviceId") VALUES (1, 'movie', 603, 2)"#,
                (2, -1),
            ),
            (r#"UPDATE "media" SET "serviceId4k" = 3"#, (3, -1)),
            (
                r#"INSERT INTO "override_rule" ("radarrServiceId") VALUES (4)"#,
                (4, -1),
            ),
            (
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "serverId") VALUES (1, 5, 'movie', 1, 5)"#,
                (5, -1),
            ),
            (
                r#"INSERT INTO "media_service_status" ("mediaId", "serviceId") VALUES (1, 6)"#,
                (6, 6),
            ),
            (
                r#"UPDATE "media_request" SET "serverId" = 7, "isServiceRequest" = true"#,
                (7, 7),
            ),
        ] {
            scratch::run(db, &[sql]).await?;
            assert_eq!(
                (
                    highest("movie", true).await?,
                    highest("movie", false).await?
                ),
                expected,
                "{sql}"
            );
        }
        assert_eq!(highest("tv", true).await?, -1, "none of it is Sonarr's");
        Ok(())
    }

    #[tokio::test]
    async fn retiring_a_server_closes_only_its_open_requests() -> Result<()> {
        let scratch = scratch::sqlite("serviceslot-retire").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId") VALUES (2, 'movie', 603)"#,
                // 2-6: server 1 in every status. 7: server 2. 8: a standard
                // request there. 9: Radarr's server 1.
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "isServiceRequest", "serverId") VALUES
                    (2, 1, 'tv', 1, true, 1), (3, 2, 'tv', 1, true, 1), (4, 3, 'tv', 1, true, 1),
                    (5, 4, 'tv', 1, true, 1), (6, 5, 'tv', 1, true, 1), (7, 1, 'tv', 1, true, 2),
                    (8, 1, 'tv', 1, false, 1), (9, 1, 'movie', 2, true, 1)"#,
                r#"INSERT INTO "season_request" ("seasonNumber", "status", "requestId") VALUES
                    (1, 1, 2), (1, 2, 3), (1, 3, 4), (1, 4, 5), (1, 5, 6), (1, 1, 7), (1, 1, 8)"#,
                r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status") VALUES
                    (1, 1, 5), (1, 2, 5), (2, 1, 5)"#,
            ],
        )
        .await?;
        let media = r#"SELECT * FROM "media""#;
        let before = db.rows(media, &[]).await?;
        retire(db, "tv", 1).await?;
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media_request" ORDER BY "id""#).await?,
            [1, 3, 3, 3, 3, 5, 1, 1, 1],
            "pending, approved and failed ones of that server"
        );
        assert_eq!(
            ints(
                db,
                r#"SELECT "status" FROM "season_request" ORDER BY "requestId""#
            )
            .await?,
            [1, 3, 3, 3, 3, 5, 1, 1],
            "their seasons with them"
        );
        assert_eq!(
            ints(
                db,
                r#"SELECT "mediaId" * 10 + "serviceId" FROM "media_service_status" ORDER BY 1"#
            )
            .await?,
            [12, 21],
            "the other server's and the movie's statuses stay"
        );
        assert_eq!(db.rows(media, &[]).await?, before, "media is untouched");
        Ok(())
    }

    #[test]
    fn season_statuses_round_trip() {
        let seasons = BTreeMap::from([(0, 1), (1, 5), (12, 3)]);
        let stored = store_seasons(&seasons);
        assert_eq!(
            parse_seasons(stored.as_deref()),
            seasons,
            "as they were stored"
        );
        assert_eq!(store_seasons(&BTreeMap::new()), None, "none is NULL");
        assert!(parse_seasons(None).is_empty(), "NULL is none");
        assert!(parse_seasons(Some("not json")).is_empty(), "unreadable");
        assert_eq!(
            parse_seasons(Some(r#"{"1": 5, "x": 5, "2": "5"}"#)),
            BTreeMap::from([(1, 5)]),
            "entries that aren't numbers are skipped"
        );
    }

    #[tokio::test]
    async fn slot_sql_picks_the_requests_of_one_copy() -> Result<()> {
        let scratch = scratch::sqlite("serviceslot-sql").await?;
        let db = &scratch.db;
        scratch::run(
            db,
            &[r#"INSERT INTO "media_request" ("id", "status", "type", "is4k", "isServiceRequest", "serverId") VALUES
                (1, 1, 'movie', false, false, NULL), (2, 1, 'movie', false, false, 1),
                (3, 1, 'movie', true, false, 1), (4, 1, 'movie', false, true, 1),
                (5, 1, 'movie', false, true, 2)"#],
        )
        .await?;
        for (slot, expected) in [
            (Slot::Standard, vec![1, 2]),
            (Slot::Uhd, vec![3]),
            (Slot::Service(1), vec![4]),
            (Slot::Service(2), vec![5]),
            (Slot::Service(NO_SERVER), vec![]),
        ] {
            let sql = format!(
                r#"SELECT r."id" FROM "media_request" r WHERE {} ORDER BY r."id""#,
                slot.sql("r")
            );
            assert_eq!(ints(db, &sql).await?, expected, "{slot:?}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn one_row_per_title_and_server() -> Result<()> {
        let scratch = scratch::sqlite("serviceslot-rows").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        let exec = &mut Exec::Db(db);
        let mut row = ServiceStatusRow {
            service_id: 1,
            status: 3,
            external_service_id: Some(42),
            external_service_slug: Some(String::from("show")),
            season_statuses: BTreeMap::from([(1, 3)]),
        };
        upsert(exec, 1, &row).await?;
        let (sql, binds) = release(1, &row, Some(&[1])).context("release")?;
        row.season_statuses.insert(2, M_PROCESSING);
        upsert(exec, 1, &row).await?;
        assert_eq!(
            exec.execute(&sql, &binds).await?,
            0,
            "new season survives stale release"
        );
        row.status = M_PARTIAL;
        row.season_statuses = BTreeMap::from([(1, 5), (2, 3)]);
        upsert(exec, 1, &row).await?;
        let other = ServiceStatusRow {
            service_id: 2,
            status: 3,
            ..ServiceStatusRow::default()
        };
        upsert(exec, 1, &other).await?;

        let loaded = db
            .media_by_ids(&[1], true)
            .await?
            .pop()
            .context("media 1")?;
        assert_eq!(
            loaded.services,
            [row.clone(), other.clone()],
            "one row per server, as last written"
        );
        let by_tmdb = db.media_by_tmdb(1399, "tv").await?.context("the series")?;
        assert_eq!(by_tmdb.services, loaded.services, "by TMDB id too");
        assert_eq!(loaded.status_in(Slot::Standard), 2, "the default copy");
        assert_eq!(loaded.status_in(Slot::Uhd), M_UNKNOWN, "the 4K copy");
        assert_eq!(loaded.status_in(Slot::Service(1)), M_PARTIAL, "server 1");
        assert_eq!(loaded.status_in(Slot::Service(3)), M_UNKNOWN, "no row");
        let season = |slot, number| loaded.season_status_in(slot, number);
        assert_eq!(season(Slot::Standard, 1), Some(2), "the default season");
        assert_eq!(season(Slot::Service(1), 1), Some(5), "the server's season");
        assert_eq!(season(Slot::Standard, 2), None, "only on the server");
        assert_eq!(season(Slot::Service(2), 1), None, "no seasons recorded");

        mark_gone(exec, 1, 1).await?;
        mark_gone(exec, 1, 2).await?;
        let statuses = r#"SELECT "status" FROM "media_service_status" ORDER BY "serviceId""#;
        assert_eq!(
            ints(db, statuses).await?,
            [M_DELETED, M_UNKNOWN],
            "partly there is deleted, still downloading was never there"
        );
        mark_gone(exec, 1, 1).await?;
        assert_eq!(
            ints(db, statuses).await?,
            [M_DELETED, M_UNKNOWN],
            "deleted stays deleted"
        );
        let gone = db
            .media_by_ids(&[1], false)
            .await?
            .pop()
            .context("media 1")?;
        assert_eq!(
            gone.services.first(),
            Some(&ServiceStatusRow {
                service_id: 1,
                status: M_DELETED,
                ..ServiceStatusRow::default()
            }),
            "without ids or seasons"
        );
        assert_eq!(
            ints(db, r#"SELECT "status" FROM "media" WHERE "id" = 1"#).await?,
            [2],
            "the default copy is untouched"
        );

        scratch::run(db, &[r#"DELETE FROM "media" WHERE "id" = 1"#]).await?;
        assert!(
            ints(db, statuses).await?.is_empty(),
            "gone with the media row"
        );
        Ok(())
    }
}
