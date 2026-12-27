//! What happens around a `MediaRequest` save in Node.
//!
//! That is the entity's own listeners (`notifyNewRequest`, `notifyApprovedOrDeclined`), the
//! request subscriber (`sendToRadarr`, `sendToSonarr`,
//! `updateParentStatus`, the availability notifications) and the request
//! notifications they send.
//!
//! The entity is passed by `&mut` through the chain because Node shares
//! one object: a nested save (marking a request `FAILED` or `COMPLETED`)
//! changes what the outer steps and the route's answer see.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::arr::{Arr, MovieOptions, SeriesAdded, SeriesOptions};
use crate::db::{
    Bind, Db, EpisodeRequestRow, MediaRow, RequestRow, UserRecord, UserSettingsRecord,
};
use crate::dbtx::Exec;
use crate::jellyfin::{join_all, Job};
use crate::jobs::syncutil::Tx;
use crate::media::js_string;
use crate::notify::{self, Kind, Payload, Person, RequestInfo};
use crate::routes::requestcreate::REQUEST_LOCK;
use crate::serviceslot::{self, ServiceStatusRow, Slot};
use crate::settings::public::truthy;
use crate::settings::Settings;
use crate::state::AppState;

/// `MediaRequestStatus`.
pub const PENDING: i64 = 1;
/// `APPROVED`.
pub const APPROVED: i64 = 2;
/// `DECLINED`.
pub const DECLINED: i64 = 3;
/// `FAILED`.
pub const FAILED: i64 = 4;
/// `COMPLETED`.
pub const COMPLETED: i64 = 5;

/// `MediaStatus`.
const M_UNKNOWN: i64 = 1;
const M_PENDING: i64 = 2;
const M_PROCESSING: i64 = 3;
const M_PARTIAL: i64 = 4;
const M_AVAILABLE: i64 = 5;
const M_BLOCKLISTED: i64 = 6;
const M_DELETED: i64 = 7;

type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Shared state and the settings in force.
#[derive(Debug, Clone)]
pub struct Lc {
    /// Database and clients.
    pub state: Arc<AppState>,
    /// settings.json.
    pub settings: Arc<Settings>,
}

/// Which selection of an ongoing request counts while Sonarr is slow: it
/// can be replaced, under the same id, before the earlier one is sent.
#[derive(Debug, Default)]
pub struct Sends(Mutex<HashMap<i64, Sending>>);

#[derive(Debug, Default)]
struct Sending {
    /// How often the request was replaced since the start.
    replaced: u64,
    // Held from approval until all background adds for this request exit.
    delivery: std::sync::Weak<()>,
    /// Held during an add, so that the newest selection is sent last.
    turn: Arc<tokio::sync::Mutex<()>>,
}

impl Sends {
    pub(crate) fn delivery(&self, id: i64) -> Arc<()> {
        let mut sends = crate::sync::lock(&self.0);
        let entry = sends.entry(id).or_default();
        let token = entry.delivery.upgrade().unwrap_or_default();
        entry.delivery = Arc::downgrade(&token);
        drop(sends);
        token
    }

    pub(crate) fn delivering(&self, id: i64) -> bool {
        crate::sync::lock(&self.0)
            .get(&id)
            .is_some_and(|s| s.delivery.strong_count() != 0)
    }

    pub(crate) fn deliveries(&self, group: &[Entity]) -> Vec<Arc<()>> {
        group
            .iter()
            .filter(|e| e.row.status == APPROVED && matches!(e.row.slot(), Slot::Service(_)))
            .map(|e| self.delivery(e.row.id))
            .collect()
    }

    fn replaced(&self, request_id: i64) -> u64 {
        crate::sync::lock(&self.0)
            .get(&request_id)
            .map_or(0, |s| s.replaced)
    }

    fn turn(&self, request_id: i64) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            &crate::sync::lock(&self.0)
                .entry(request_id)
                .or_default()
                .turn,
        )
    }

    /// The request was replaced and the new selection is about to be sent:
    /// copies loaded before no longer speak for it. Called under
    /// [`REQUEST_LOCK`], once the replacement is committed.
    pub fn supersede(&self, request_id: i64) {
        crate::sync::lock(&self.0)
            .entry(request_id)
            .or_default()
            .replaced += 1;
    }
}

/// A user relation as loaded.
pub type UserRel = (UserRecord, Option<UserSettingsRecord>);

/// The in-memory `MediaRequest` with the relations the hooks read.
#[derive(Debug, Clone)]
pub struct Entity {
    /// The row with its seasons and episodes.
    pub row: RequestRow,
    /// The eager `media` relation, as loaded with the request.
    pub media: Option<MediaRow>,
    /// `requestedBy`.
    pub requested_by: Option<UserRel>,
    /// `modifiedBy`.
    pub modified_by: Option<UserRel>,
    /// How often the request had been replaced when this was loaded.
    pub replaced: u64,
}

impl Entity {
    fn person((u, s): &UserRel) -> Person {
        Person::from_records(u, s.as_ref())
    }

    /// `version` names the copies the request is for, when they need a name.
    fn info(&self, version: Option<String>) -> RequestInfo {
        RequestInfo {
            id: self.row.id,
            is4k: self.row.is4k,
            version,
            pending: self.row.status == PENDING,
            requested_by: self
                .requested_by
                .as_ref()
                .map(Self::person)
                .unwrap_or_default(),
            modified_by: self.modified_by.as_ref().map(Self::person),
        }
    }
}

/// Whether the copy a request asks for is available, so there is nothing
/// to send.
///
/// For a series the title's own status answers, as in Node. A labelled
/// server's copy goes by the requested seasons instead: that server only
/// follows what was asked of it, so "all it has" isn't "all requested".
fn copy_available(media: &MediaRow, row: &RequestRow) -> bool {
    let slot = row.slot();
    if matches!(slot, Slot::Service(_)) && row.request_type == "tv" {
        seasons_available(media, row)
    } else {
        media.status_in(slot) == M_AVAILABLE
    }
}

/// Whether every season a request asks for is available in its copy.
fn seasons_available(media: &MediaRow, row: &RequestRow) -> bool {
    !row.seasons.is_empty()
        && row
            .seasons
            .iter()
            .all(|s| media.season_status_in(row.slot(), s.season_number) == Some(M_AVAILABLE))
}

impl Lc {
    /// Load a request with the relations a `find` with eager relations
    /// gives.
    ///
    /// # Errors
    ///
    /// Fails on database errors.
    pub async fn load(&self, id: i64) -> Result<Option<Entity>> {
        let db = &self.state.db;
        let replaced = self.state.sends.replaced(id);
        let Some(row) = db.request_by_id(id).await? else {
            return Ok(None);
        };
        let media = match row.media_id {
            Some(media_id) => db.media_by_ids(&[media_id], true).await?.pop(),
            None => None,
        };
        let requested_by = match row.requested_by_id {
            Some(uid) => db.user_record(uid).await?,
            None => None,
        };
        let modified_by = match row.modified_by_id {
            Some(uid) => db.user_record(uid).await?,
            None => None,
        };
        Ok(Some(Entity {
            row,
            media,
            requested_by,
            modified_by,
            replaced,
        }))
    }

    /// Whether a newer selection took over the request since `e` was
    /// loaded.
    fn superseded(&self, e: &Entity) -> bool {
        self.state.sends.replaced(e.row.id) != e.replaced
    }

    /// Under `REQUEST_LOCK`, stop stale sends and return the actual terminal
    /// snapshot so later approval hooks cannot decline completed children.
    async fn closed(&self, e: &mut Entity) -> Result<bool> {
        if !matches!(e.row.slot(), Slot::Service(_)) {
            return Ok(false);
        }
        if let Some(row) = self.state.db.request_by_id(e.row.id).await? {
            if matches!(row.status, DECLINED | COMPLETED) {
                e.row = row;
                return Ok(true);
            }
            if let Slot::Service(id) = e.row.slot() {
                let key = serviceslot::retirement_key(&e.row.request_type, id);
                if self.state.settings.current().await?.data().get(&key) == Some(&Value::Bool(true))
                {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        tracing::info!(
            "Request {} was closed or deleted, while it was being sent; it is not sent",
            e.row.id
        );
        e.row.status = DECLINED;
        Ok(true)
    }

    // Drain an in-flight add before removing a copy or retiring its server.
    async fn delivery_guard(e: &Entity) -> Option<tokio::sync::OwnedRwLockReadGuard<()>> {
        if let Slot::Service(id) = e.row.slot() {
            Some(
                serviceslot::server_lock(&e.row.request_type, id)
                    .read_owned()
                    .await,
            )
        } else {
            None
        }
    }

    /// [`Self::closed`], asked right before another server is.
    async fn closed_by_now(&self, e: &mut Entity) -> Result<bool> {
        let _guard = REQUEST_LOCK.lock().await;
        self.closed(e).await
    }

    fn main_locale(&self) -> String {
        let locale = self.settings.str("/main/locale");
        if locale.is_empty() {
            String::from("en")
        } else {
            locale.to_owned()
        }
    }

    /// `requestRepository.save(entity)` for an existing request: writes
    /// what changed (the row and its cascaded seasons and episodes) and,
    /// when the row itself changed, runs the update hooks.
    pub fn save<'a>(&'a self, e: &'a mut Entity) -> Boxed<'a, Result<()>> {
        self.save_all(std::slice::from_mut(e))
    }

    /// [`Self::save`] for requests that are decided together: all are
    /// written or none, and one notification tells about them.
    pub fn save_all<'a>(&'a self, group: &'a mut [Entity]) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            let changed = self.write_all(group).await?;
            self.after_updates(group, &changed).await;
            Ok(())
        })
    }

    /// The writes of [`Self::save_all`]; which of the request rows changed,
    /// for [`Self::after_updates`].
    ///
    /// # Errors
    ///
    /// Fails on database errors, with nothing written.
    pub async fn write_all(&self, group: &mut [Entity]) -> Result<Vec<bool>> {
        write_requests(&self.state.db, group, true).await
    }

    /// The hooks of [`Self::save_all`], for the requests that `changed`.
    pub async fn after_updates(&self, group: &mut [Entity], changed: &[bool]) {
        let updated: Vec<&mut Entity> = group
            .iter_mut()
            .zip(changed)
            .filter_map(|(e, changed)| changed.then_some(e))
            .collect();
        self.notify_approved_or_declined(&as_shared(&updated), false);
        // All at once: a server that is slow or down doesn't keep the others
        // of the group waiting. A scan would take a request that is approved
        // but unknown to its server for one that was removed there.
        let mut jobs: Vec<Job<'_, ()>> = Vec::new();
        for e in updated {
            jobs.push(Box::pin(self.carry_out(e)));
        }
        join_all(jobs).await;
    }

    /// [`Self::save`] unless the request was replaced or closed meanwhile;
    /// whether it still was this one.
    async fn save_unless_outdated(&self, e: &mut Entity) -> Result<bool> {
        // A replacement holds the lock from reading the request to its commit.
        let guard = REQUEST_LOCK.lock().await;
        if self.superseded(e) || self.closed(e).await? {
            return Ok(false);
        }
        let changed = self.write(e, true).await?;
        drop(guard);
        if changed {
            self.after_update(e).await;
        }
        Ok(true)
    }

    /// The writes of a save ([`write_requests`]); whether the request row
    /// changed, for [`Self::after_update`].
    async fn write(&self, e: &mut Entity, with_row: bool) -> Result<bool> {
        let changed = write_requests(&self.state.db, std::slice::from_mut(e), with_row).await?;
        Ok(changed.contains(&true))
    }

    /// `@AfterUpdate` listener, then the subscriber's `afterUpdate`.
    pub async fn after_update(&self, e: &mut Entity) {
        self.notify_approved_or_declined(&[e], false);
        self.carry_out(e).await;
    }

    /// The subscriber's `afterUpdate`: send what was approved, bring the
    /// title's status in line, and tell when a request was completed.
    async fn carry_out(&self, e: &mut Entity) {
        // A request completed on the way was notified by that save.
        // A concurrent scan owns its completion notification too.
        let mut notified = e.row.status == APPROVED && matches!(e.row.slot(), Slot::Service(_));
        match self.send_to_radarr(e).await {
            Ok(completed) => notified |= completed,
            Err(err) => {
                tracing::error!("Error while sending to *arr in afterUpdate subscriber: {err:#}");
            }
        }
        match self.send_to_sonarr(e).await {
            Ok(completed) => notified |= completed,
            Err(err) => {
                tracing::error!("Error while sending to *arr in afterUpdate subscriber: {err:#}");
            }
        }
        match self.update_parent_status(e).await {
            Ok(()) => {
                if !notified && e.row.status == COMPLETED {
                    let tv = e.media.as_ref().is_some_and(|m| m.media_type == "tv");
                    let result = if tv {
                        self.notify_available_series(e).await
                    } else {
                        self.notify_available_movie(e).await
                    };
                    if let Err(err) = result {
                        tracing::error!(
                            "Something went wrong sending media notification(s): {err:#}"
                        );
                    }
                }
            }
            Err(err) => tracing::error!(
                "Error while updating parent status in afterUpdate subscriber: {err:#}"
            ),
        }
    }

    /// What follows the insert of new requests, all of one press of the
    /// button: the entity's `@AfterInsert` listeners (`notifyNewRequest`,
    /// `autoapprovalNotification`), once for all of them, then for each the
    /// subscriber's `afterInsert` (`sendToRadarr`, `sendToSonarr`,
    /// `updateParentStatus`). A nested save (`COMPLETED`, `FAILED`) runs the
    /// update hooks as usual.
    pub async fn after_insert(&self, group: &mut [Entity]) {
        let pending: Vec<&Entity> = group.iter().filter(|e| e.row.status == PENDING).collect();
        if let Some(first) = pending.first() {
            if first.media.is_some() {
                self.notify_together(&pending, Kind::MediaPending);
                if first.row.is_auto_request {
                    self.notify_together(&pending, Kind::MediaAutoRequested);
                }
            } else {
                tracing::error!("Media data not found");
            }
        }
        self.notify_approved_or_declined(&group.iter().collect::<Vec<_>>(), true);
        // All at once, as in `after_updates`.
        let mut jobs: Vec<Job<'_, ()>> = Vec::new();
        for e in group {
            jobs.push(Box::pin(self.send_new(e)));
        }
        join_all(jobs).await;
    }

    /// The subscriber's `afterInsert` for one request.
    async fn send_new(&self, e: &mut Entity) {
        let mut sent = self.send_to_radarr(e).await;
        if sent.is_ok() {
            sent = self.send_to_sonarr(e).await;
        }
        if let Err(err) = sent {
            tracing::error!("Error while sending to *arr in afterInsert subscriber: {err:#}");
        }
        if let Err(err) = self.update_parent_status(e).await {
            tracing::error!(
                "Error while updating parent status in afterInsert subscriber: {err:#}"
            );
        }
    }

    /// `notifyApprovedOrDeclined`, once for requests decided together. One
    /// whose copy is already available is told so on its own.
    fn notify_approved_or_declined(&self, group: &[&Entity], auto_approved: bool) {
        let mut decided: Vec<&Entity> = Vec::new();
        for e in group {
            if e.row.status != APPROVED && e.row.status != DECLINED {
                continue;
            }
            let Some(media) = &e.media else {
                tracing::error!("Media data not found");
                continue;
            };
            if e.row.status == APPROVED && copy_available(media, &e.row) {
                self.send_request_notification(e, media.clone(), Kind::MediaAvailable);
            } else {
                decided.push(e);
            }
        }
        let Some(first) = decided.first() else {
            return;
        };
        let approved = first.row.status == APPROVED;
        self.notify_together(
            &decided,
            match (approved, auto_approved) {
                (true, true) => Kind::MediaAutoApproved,
                (true, false) => Kind::MediaApproved,
                (false, _) => Kind::MediaDeclined,
            },
        );
        if approved && auto_approved && first.row.is_auto_request {
            self.notify_together(&decided, Kind::MediaAutoRequested);
        }
    }

    /// One notification about requests one press made: the first, naming
    /// every copy and with the seasons asked for in any of them.
    fn notify_together(&self, group: &[&Entity], kind: Kind) {
        let Some(first) = group.first() else {
            return;
        };
        let Some(media) = first.media.clone() else {
            return;
        };
        let mut told = (*first).clone();
        for season in group.iter().skip(1).flat_map(|e| &e.row.seasons) {
            let seasons = &mut told.row.seasons;
            if !seasons
                .iter()
                .any(|s| s.season_number == season.season_number)
            {
                seasons.push(season.clone());
                seasons.sort_by_key(|s| s.season_number);
            }
        }
        self.spawn_notification(told, self.version_names(group), media, kind);
    }

    /// What a notification calls the copies of these requests: nothing for
    /// a standard or 4K one alone, `Standard + Dub` for several.
    fn version_names(&self, group: &[&Entity]) -> Option<String> {
        if let [only] = group {
            return self.service_label(only);
        }
        let names: Vec<String> = group
            .iter()
            .map(|e| {
                self.service_label(e)
                    .unwrap_or_else(|| String::from("Standard"))
            })
            .collect();
        (!names.is_empty()).then(|| names.join(" + "))
    }

    /// What notifications call the labelled server a service request is
    /// for; `None` for the other copies. One no longer configured is still
    /// named, so that the text isn't taken for the default copy's.
    fn service_label(&self, e: &Entity) -> Option<String> {
        let Slot::Service(id) = e.row.slot() else {
            return None;
        };
        serviceslot::label(&self.settings, &e.row.request_type, id).or_else(|| {
            Some(if id == serviceslot::NO_SERVER {
                String::from("unknown server")
            } else {
                format!("server {id}")
            })
        })
    }

    /// `MediaRequest.sendNotification`: in the background, as Node does not
    /// await it.
    pub fn send_request_notification(&self, e: &Entity, media: MediaRow, kind: Kind) {
        self.spawn_notification(e.clone(), self.service_label(e), media, kind);
    }

    fn spawn_notification(&self, e: Entity, version: Option<String>, media: MediaRow, kind: Kind) {
        let lc = self.clone();
        tokio::spawn(async move {
            if let Err(err) = lc.request_notification(&e, version, media, kind).await {
                tracing::error!("Something went wrong sending media notification(s): {err:#}");
            }
        });
    }

    async fn request_notification(
        &self,
        e: &Entity,
        version: Option<String>,
        media: MediaRow,
        kind: Kind,
    ) -> Result<()> {
        let four = if e.row.is4k { "4K " } else { "" };
        let media_type = if e.row.request_type == "movie" {
            "Movie"
        } else {
            "Series"
        };
        let (event, notify_admin, notify_system) = match kind {
            Kind::MediaAvailable => (
                Some(format!("{four}{media_type} Now Available")),
                false,
                true,
            ),
            Kind::MediaApproved => (
                Some(format!("{four}{media_type} Request Approved")),
                false,
                true,
            ),
            Kind::MediaDeclined => (
                Some(format!("{four}{media_type} Request Declined")),
                false,
                true,
            ),
            Kind::MediaPending => (Some(format!("New {four}{media_type} Request")), true, true),
            Kind::MediaAutoRequested => (
                Some(format!(
                    "{four}{media_type} Request Automatically Submitted"
                )),
                false,
                false,
            ),
            Kind::MediaAutoApproved => (
                Some(format!("{four}{media_type} Request Automatically Approved")),
                true,
                true,
            ),
            Kind::MediaFailed => (
                Some(format!("{four}{media_type} Request Failed")),
                true,
                true,
            ),
            Kind::Test
            | Kind::IssueCreated
            | Kind::IssueComment
            | Kind::IssueResolved
            | Kind::IssueReopened
            | Kind::NewSeason
            | Kind::ReleaseDateChanged => (None, true, true),
        };
        let info = e.info(version);
        let event = event.map(|text| labelled_event(text, info.version.as_deref()));
        let notify_user = if notify_admin {
            None
        } else {
            Some(info.requested_by.clone())
        };
        let mut payload = Payload {
            event,
            notify_admin,
            notify_system,
            notify_user,
            request: Some(info),
            ..Payload::default()
        };
        if e.row.request_type == "movie" {
            let movie = self
                .state
                .tmdb
                .movie(media.tmdb_id, &self.main_locale())
                .await?;
            fill_title(&mut payload, &movie, "title", "release_date");
        } else if e.row.request_type == "tv" {
            let tv = self
                .state
                .tmdb
                .tv(media.tmdb_id, &self.main_locale())
                .await?;
            fill_title(&mut payload, &tv, "name", "first_air_date");
            payload.extra = vec![requested_extra(&e.row)];
        } else {
            return Ok(());
        }
        payload.media = Some(media);
        notify::send(
            Arc::clone(&self.state),
            Arc::clone(&self.settings),
            kind,
            payload,
        );
        Ok(())
    }

    /// `notifyAvailableMovie`.
    async fn notify_available_movie(&self, e: &Entity) -> Result<()> {
        let Some(media_id) = e.row.media_id else {
            return Ok(());
        };
        let Some(latest) = self.state.db.media_by_ids(&[media_id], true).await?.pop() else {
            return Ok(());
        };
        if latest.status_in(e.row.slot()) != M_AVAILABLE {
            return Ok(());
        }
        let tmdb_id = e.media.as_ref().map_or(latest.tmdb_id, |m| m.tmdb_id);
        let movie = self.state.tmdb.movie(tmdb_id, &self.main_locale()).await?;
        let info = e.info(self.service_label(e));
        let mut payload = Payload {
            event: Some(labelled_event(
                format!(
                    "{}Movie Request Now Available",
                    if e.row.is4k { "4K " } else { "" }
                ),
                info.version.as_deref(),
            )),
            notify_admin: false,
            notify_system: true,
            notify_user: Some(info.requested_by.clone()),
            request: Some(info),
            watch_url: self.watch_url(&latest, e),
            ..Payload::default()
        };
        fill_title(&mut payload, &movie, "title", "release_date");
        payload.media = Some(latest);
        notify::send(
            Arc::clone(&self.state),
            Arc::clone(&self.settings),
            Kind::MediaAvailable,
            payload,
        );
        Ok(())
    }

    /// Where to watch what a request asked for. None for a service request:
    /// the media server links of `media` open another copy.
    fn watch_url(&self, media: &MediaRow, e: &Entity) -> Option<String> {
        if matches!(e.row.slot(), Slot::Service(_)) {
            return None;
        }
        crate::media::media_url(media, &self.settings, e.row.is4k)
    }

    /// `notifyAvailableSeries`.
    async fn notify_available_series(&self, e: &Entity) -> Result<()> {
        let Some(media_id) = e.row.media_id else {
            return Ok(());
        };
        let Some(latest) = self.state.db.media_by_ids(&[media_id], true).await?.pop() else {
            return Ok(());
        };
        let available: Vec<i64> = latest
            .seasons_in(e.row.slot())
            .into_iter()
            .filter(|(_, status)| *status == M_AVAILABLE)
            .map(|(number, _)| number)
            .collect();
        if !series_ready(&e.row, &available) {
            return Ok(());
        }
        let tmdb_id = e.media.as_ref().map_or(latest.tmdb_id, |m| m.tmdb_id);
        let tv = self.state.tmdb.tv(tmdb_id, &self.main_locale()).await?;
        let info = e.info(self.service_label(e));
        let mut payload = Payload {
            event: Some(labelled_event(
                format!(
                    "{}Series Request Now Available",
                    if e.row.is4k { "4K " } else { "" }
                ),
                info.version.as_deref(),
            )),
            notify_admin: false,
            notify_system: true,
            notify_user: Some(info.requested_by.clone()),
            extra: std::iter::once(requested_extra(&e.row))
                .chain(unavailable_extra(&e.row))
                .collect(),
            request: Some(info),
            watch_url: self.watch_url(&latest, e),
            ..Payload::default()
        };
        fill_title(&mut payload, &tv, "name", "first_air_date");
        payload.media = Some(latest);
        notify::send(
            Arc::clone(&self.state),
            Arc::clone(&self.settings),
            Kind::MediaAvailable,
            payload,
        );
        Ok(())
    }

    /// `updateParentStatus`: [`update_parent_status`].
    async fn update_parent_status(&self, e: &mut Entity) -> Result<()> {
        // Not while a labelled server is deleted: its request would be
        // closed between the look at it and the writes.
        let _guard = if matches!(e.row.slot(), Slot::Service(_)) {
            Some(REQUEST_LOCK.lock().await)
        } else {
            None
        };
        update_parent_status(&self.state.db, e).await
    }

    /// The configured server for a request (see [`pick_server`]).
    fn pick_server(&self, section: &str, e: &Entity) -> Option<(Value, bool)> {
        let servers = self.settings.get(section).and_then(Value::as_array)?;
        pick_server(servers, e.row.server_id, e.row.slot(), e.row.id)
    }

    /// The TVDB id of a show TMDB has none for, from the request's Sonarr:
    /// its `tmdb:` lookup, trusting only a series with the same TMDB id. A
    /// failed lookup is an error, not a show without an id.
    async fn tvdb_from_sonarr(&self, e: &Entity, tmdb_id: i64) -> Result<Option<i64>> {
        let Some((server, _)) = self.pick_server("/sonarr", e) else {
            return Ok(None);
        };
        let arr = Arr {
            client: &self.state.servarr,
            server: &server,
            timeout: crate::servarr::api_timeout(&self.settings),
        };
        let found = crate::sonarrmeta::series_by_tmdb(&arr, tmdb_id)
            .await
            .with_context(|| format!("Sonarr's tmdb:{tmdb_id} lookup failed"))?;
        let found = crate::sonarrmeta::first_tvdb_id(&found);
        if let Some(id) = found {
            tracing::info!(
                "TMDB has no TVDB ID for TMDB {tmdb_id}; Sonarr's lookup found TVDB {id}"
            );
        }
        Ok(found)
    }

    /// Keeps a TVDB id Sonarr's lookup found on the media row, as the Sonarr
    /// scan matches series by it; not when another media row already has
    /// it (the column is unique).
    async fn remember_tvdb_id(&self, media_id: i64, tvdb_id: i64) {
        let saved = self
            .state
            .db
            .execute(
                r#"UPDATE "media" SET "tvdbId" = ?1 WHERE "id" = ?2 AND "tvdbId" IS NULL AND NOT EXISTS (SELECT 1 FROM "media" WHERE "tvdbId" = ?1)"#,
                &[Bind::Int(tvdb_id), Bind::Int(media_id)],
            )
            .await;
        match saved {
            Ok(0) => tracing::warn!(
                "TVDB ID {tvdb_id} not saved on media {media_id}: another media row already has it"
            ),
            Ok(_) => tracing::info!("Saved TVDB ID {tvdb_id} on media {media_id}"),
            Err(err) => {
                tracing::warn!("Saving TVDB ID {tvdb_id} on media {media_id} failed: {err:#}");
            }
        }
    }

    /// The requester's tag on a server with `tagRequests`, created if
    /// missing.
    async fn requester_tag(&self, arr: &Arr<'_>, e: &Entity, tags: &mut Vec<Value>) -> Result<()> {
        let Some((user, settings)) = &e.requested_by else {
            return Ok(());
        };
        let existing = arr.tags().await?;
        let old = format!("{} - ", user.id);
        let new = format!("{}-", user.id);
        let label_of = |t: &Value| {
            t.get("label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let mut tag = existing
            .iter()
            .find(|t| label_of(t).starts_with(&old))
            .cloned();
        if tag.is_none() {
            tag = existing
                .iter()
                .find(|t| label_of(t).starts_with(&new))
                .cloned();
        }
        let tag = if let Some(tag) = tag {
            tag
        } else {
            let name = Person::from_records(user, settings.as_ref()).display_name;
            arr.create_tag(&format!("{}-{}", user.id, sanitize_display_name(&name)))
                .await?
        };
        if let Some(id) = tag.get("id").filter(|v| truthy(Some(v))) {
            if !tags.contains(id) {
                tags.push(id.clone());
            }
        } else {
            tracing::warn!("Requester has no tag and failed to add one");
        }
        Ok(())
    }

    /// `handleUnresolvedServer`: no Radarr or Sonarr server to send an
    /// approved request to. Without a server of its own the request waits
    /// for a default; when the server it names was deleted, it is completed
    /// if its title is already available and failed otherwise. A service
    /// request never waits: no default server has its copy. Whether it was
    /// completed (and so notified).
    async fn unresolved_server(&self, e: &mut Entity, service: &str) -> Result<bool> {
        let tier = if e.row.is4k { "4K " } else { "" };
        let service_request = matches!(e.row.slot(), Slot::Service(_));
        if !service_request && e.row.server_id.is_none_or(|id| id < 0) {
            let section = if service == "Radarr" {
                "/radarr"
            } else {
                "/sonarr"
            };
            if self
                .settings
                .get(section)
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
            {
                tracing::warn!("No {service} server configured, skipping request processing");
            } else {
                tracing::warn!("There is no default {tier}{service} server configured. Did you set any of your {tier}{service} servers as default?");
            }
            return Ok(false);
        }
        let Some(media_id) = e.row.media_id else {
            return Ok(false);
        };
        let Some(media) = self.state.db.media_by_ids(&[media_id], true).await?.pop() else {
            return Ok(false);
        };
        let tv = e.row.request_type == "tv";
        let available = if tv {
            seasons_available(&media, &e.row)
        } else {
            copy_available(&media, &e.row)
        };
        if available {
            tracing::warn!("Media already exists, marking request as COMPLETED");
            e.row.status = COMPLETED;
            if tv {
                for season in &mut e.row.seasons {
                    season.status = COMPLETED;
                }
            }
            return self.save_unless_outdated(e).await;
        }
        tracing::warn!(
            "The {tier}{service} server for request {} no longer exists, marking status as FAILED",
            e.row.id
        );
        if e.row.status != FAILED {
            e.row.status = FAILED;
            if self.save_unless_outdated(e).await? {
                self.send_request_notification(e, media, Kind::MediaFailed);
            }
        }
        Ok(false)
    }

    /// `sendToRadarr`: whether the request was completed, and so notified,
    /// on the way.
    fn send_to_radarr<'a>(&'a self, e: &'a mut Entity) -> Boxed<'a, Result<bool>> {
        Box::pin(async move {
            if e.row.status != APPROVED || e.row.request_type != "movie" {
                return Ok(false);
            }
            let err = match self.send_to_radarr_inner(e).await {
                Ok(completed) => return Ok(completed),
                Err(err) => err,
            };
            tracing::warn!("Failed to send movie request to Radarr due to connection or configuration error, marking status as FAILED: {err:#}");
            let media = match e.row.media_id {
                Some(id) => self.state.db.media_by_ids(&[id], true).await?.pop(),
                None => None,
            };
            if let Some(media) = media {
                e.row.status = FAILED;
                if self.save_unless_outdated(e).await? {
                    self.send_request_notification(e, media, Kind::MediaFailed);
                }
            }
            Ok(false)
        })
    }

    async fn send_to_radarr_inner(&self, e: &mut Entity) -> Result<bool> {
        if self.closed_by_now(e).await? {
            return Ok(false);
        }
        if self
            .settings
            .get("/radarr")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
        {
            return self.unresolved_server(e, "Radarr").await;
        }
        let Some((server, overrides)) = self.pick_server("/radarr", e) else {
            return self.unresolved_server(e, "Radarr").await;
        };
        let mut root = server
            .get("activeDirectory")
            .cloned()
            .unwrap_or(Value::Null);
        let mut profile = server
            .get("activeProfileId")
            .cloned()
            .unwrap_or(Value::Null);
        let mut tags: Vec<Value> = server
            .get("tags")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let row = &e.row;
        if let Some(r) = row
            .root_folder
            .as_ref()
            .filter(|r| overrides && !r.is_empty())
        {
            if Some(r.as_str()) != server.get("activeDirectory").and_then(Value::as_str) {
                root = Value::from(r.as_str());
            }
        }
        if let Some(p) = row.profile_id.filter(|p| overrides && *p != 0) {
            if server.get("activeProfileId").and_then(Value::as_i64) != Some(p) {
                profile = Value::from(p);
            }
        }
        if let Value::Array(request_tags) = crate::routes::request::tags_json(row.tags.as_deref()) {
            if overrides && Some(&request_tags) != server.get("tags").and_then(Value::as_array) {
                tags = request_tags;
            }
        }
        let media_id = e.row.media_id.context("media data not found")?;
        let Some(media) = self.state.db.media_by_ids(&[media_id], true).await?.pop() else {
            tracing::error!("Media data not found");
            return Ok(false);
        };
        if copy_available(&media, &e.row) {
            tracing::warn!("Media already exists, marking request as COMPLETED");
            e.row.status = COMPLETED;
            return self.save_unless_outdated(e).await;
        }
        let tmdb_id = e.media.as_ref().map_or(media.tmdb_id, |m| m.tmdb_id);
        let movie = self.state.tmdb.movie(tmdb_id, &self.main_locale()).await?;
        let timeout = crate::servarr::api_timeout(&self.settings).or_else(|| {
            matches!(e.row.slot(), Slot::Service(_)).then(|| std::time::Duration::from_mins(1))
        });
        let arr = Arr {
            client: &self.state.servarr,
            server: &server,
            timeout,
        };
        if truthy(server.get("tagRequests")) {
            self.requester_tag(&arr, e, &mut tags).await?;
        }
        let release = movie
            .get("release_date")
            .and_then(Value::as_str)
            .context("release_date")?;
        let year = js_year(release);
        let options = MovieOptions {
            quality_profile: profile,
            root_folder: root,
            minimum_availability: server
                .get("minimumAvailability")
                .cloned()
                .unwrap_or(Value::Null),
            title: movie.get("title").cloned().unwrap_or(Value::Null),
            tmdb_id: movie.get("id").and_then(Value::as_i64).unwrap_or(tmdb_id),
            year,
            tags,
            search_now: !truthy(server.get("preventSearch")),
        };
        let lc = self.clone();
        let mut snapshot = e.clone();
        let delivery = matches!(snapshot.row.slot(), Slot::Service(_))
            .then(|| lc.state.sends.delivery(snapshot.row.id));
        tokio::spawn(async move {
            let arr = Arr {
                client: &lc.state.servarr,
                server: &server,
                timeout,
            };
            let _server = Self::delivery_guard(&snapshot).await;
            let result = match lc.closed_by_now(&mut snapshot).await {
                Ok(true) => return,
                Ok(false) => arr.add_movie(&options).await,
                Err(err) => Err(err),
            };
            match result {
                Ok(added) => {
                    if let Err(err) = lc.record_service(&snapshot, &server, &added).await {
                        tracing::error!("recording the Radarr movie failed: {err:#}");
                    }
                }
                Err(err) => {
                    tracing::warn!("Something went wrong sending movie request to Radarr, marking status as FAILED: {err:#}");
                    let mut failed = snapshot;
                    failed.row.status = FAILED;
                    match lc.save_unless_outdated(&mut failed).await {
                        Ok(true) => {}
                        Ok(false) => return,
                        Err(err) => tracing::error!("Failed to mark request as FAILED: {err:#}"),
                    }
                    lc.send_request_notification(&failed, media, Kind::MediaFailed);
                }
            }
            drop(delivery);
        });
        tracing::info!("Sent request to Radarr");
        Ok(false)
    }

    /// The `.then` of an add: the media row learns its server, id and slug.
    /// For a service request that server's status row does, and the media
    /// row, which describes another copy, stays as it is.
    async fn record_service(&self, e: &Entity, server: &Value, added: &Value) -> Result<()> {
        let media_id = e.row.media_id.context("Media data not found")?;
        if let Slot::Service(id) = e.row.slot() {
            let external = (
                added.get("id").and_then(Value::as_i64),
                added
                    .get("titleSlug")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            );
            // Not while that server is deleted, which takes the row away.
            let _guard = REQUEST_LOCK.lock().await;
            return await_copy(&self.state.db, &e.row, media_id, id, Some(external)).await;
        }
        let suffix = if e.row.is4k { "4k" } else { "" };
        self.state
            .db
            .execute(
                &format!(
                    r#"UPDATE "media" SET "externalServiceId{suffix}" = ?1, "externalServiceSlug{suffix}" = ?2, "serviceId{suffix}" = ?3, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?4"#
                ),
                &[
                    Bind::OptInt(added.get("id").and_then(Value::as_i64)),
                    Bind::OptText(added.get("titleSlug").and_then(Value::as_str).map(str::to_owned)),
                    Bind::OptInt(server.get("id").and_then(Value::as_i64)),
                    Bind::Int(media_id),
                ],
            )
            .await?;
        Ok(())
    }

    /// `sendToSonarr`: whether the request was completed, and so notified,
    /// on the way.
    fn send_to_sonarr<'a>(&'a self, e: &'a mut Entity) -> Boxed<'a, Result<bool>> {
        Box::pin(async move {
            if e.row.status != APPROVED || e.row.request_type != "tv" {
                return Ok(false);
            }
            let err = match self.send_to_sonarr_inner(e).await {
                Ok(completed) => return Ok(completed),
                Err(err) => err,
            };
            if self.superseded(e) {
                log_superseded(e, Some(&err));
                return Ok(false);
            }
            tracing::warn!("Failed to send series request to Sonarr due to connection or configuration error, marking status as FAILED: {err:#}");
            let media = match e.row.media_id {
                Some(id) => self.state.db.media_by_ids(&[id], true).await?.pop(),
                None => None,
            };
            if let Some(media) = media {
                if self.mark_failed_quietly(e).await? {
                    self.send_request_notification(e, media, Kind::MediaFailed);
                }
            }
            Ok(false)
        })
    }

    /// `requestRepository.update(id, { status: FAILED })`: no hooks. Not
    /// when the request was replaced meanwhile, as the failure isn't the new
    /// selection's, or closed. Whether it was marked.
    async fn mark_failed_quietly(&self, e: &mut Entity) -> Result<bool> {
        // A replacement holds the lock from reading the request to its commit.
        let _guard = REQUEST_LOCK.lock().await;
        if self.superseded(e) || self.closed(e).await? {
            return Ok(false);
        }
        e.row.status = FAILED;
        self.state
            .db
            .execute(
                r#"UPDATE "media_request" SET "status" = ?1, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2"#,
                &[Bind::Int(FAILED), Bind::Int(e.row.id)],
            )
            .await?;
        Ok(true)
    }

    async fn send_to_sonarr_inner(&self, e: &mut Entity) -> Result<bool> {
        if self.closed_by_now(e).await? {
            return Ok(false);
        }
        if self
            .settings
            .get("/sonarr")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
        {
            return self.unresolved_server(e, "Sonarr").await;
        }
        // Before the media: a request without a server is neither completed
        // nor looked up in Sonarr.
        if self.pick_server("/sonarr", e).is_none() {
            return self.unresolved_server(e, "Sonarr").await;
        }
        let db = &self.state.db;
        let media_id = e.row.media_id.context("Media data not found")?;
        let media = db
            .media_by_ids(&[media_id], true)
            .await?
            .pop()
            .context("Media data not found")?;
        let selection = e
            .row
            .episode_selection_type
            .as_ref()
            .is_some_and(|t| !t.is_empty())
            || !e.row.episodes.is_empty();
        if copy_available(&media, &e.row) && !selection {
            tracing::warn!("Media already exists, marking request as COMPLETED");
            e.row.status = COMPLETED;
            for season in &mut e.row.seasons {
                season.status = COMPLETED;
            }
            for episode in &mut e.row.episodes {
                episode.status = COMPLETED;
            }
            return self.save_unless_outdated(e).await;
        }
        let series = self
            .state
            .tmdb
            .tv(media.tmdb_id, &self.main_locale())
            .await?;
        let tvdb_id = series
            .pointer("/external_ids/tvdb_id")
            .and_then(Value::as_i64)
            .or(media.tvdb_id);
        let tvdb_id = if tvdb_id.is_some() {
            tvdb_id
        } else {
            // For a service request too: it names the title, whichever copy
            // was asked for, and the scans find the series by it.
            let found = self.tvdb_from_sonarr(e, media.tmdb_id).await?;
            if let Some(id) = found {
                self.remember_tvdb_id(media_id, id).await;
            }
            found
        };
        // The caller marks the request failed. The title stays, with everyone
        // else's requests, issues and watchlist entries for it.
        let tvdb_id = tvdb_id.context("TVDB ID not found")?;
        let anime = crate::routes::tv::is_anime(&series);
        let Some((server, overrides)) = self.pick_server("/sonarr", e) else {
            return self.unresolved_server(e, "Sonarr").await;
        };
        let field = |k: &str| server.get(k).cloned().unwrap_or(Value::Null);
        let anime_or = |anime_key: &str, key: &str| {
            if anime && truthy(server.get(anime_key)) {
                field(anime_key)
            } else {
                field(key)
            }
        };
        let series_type = if anime {
            server
                .get("animeSeriesType")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| Value::from("anime"))
        } else {
            server
                .get("seriesType")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| Value::from("standard"))
        };
        let mut root = anime_or("activeAnimeDirectory", "activeDirectory");
        let mut profile = anime_or("activeAnimeProfileId", "activeProfileId");
        let mut language = anime_or("activeAnimeLanguageProfileId", "activeLanguageProfileId");
        let routing_tags: Vec<Value> = server
            .get(if anime { "animeTags" } else { "tags" })
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut tags = routing_tags.clone();
        let row = &e.row;
        if let Some(r) = row
            .root_folder
            .as_ref()
            .filter(|r| overrides && !r.is_empty())
        {
            if Some(r.as_str()) != root.as_str() {
                root = Value::from(r.as_str());
            }
        }
        if let Some(p) = row.profile_id.filter(|p| overrides && *p != 0) {
            if profile.as_i64() != Some(p) {
                profile = Value::from(p);
            }
        }
        if let Some(l) = row.language_profile_id.filter(|l| overrides && *l != 0) {
            if language.as_i64() != Some(l) {
                language = Value::from(l);
            }
        }
        if let Value::Array(request_tags) = crate::routes::request::tags_json(row.tags.as_deref()) {
            if overrides && request_tags != routing_tags {
                tags = request_tags;
            }
        }
        let timeout = crate::servarr::api_timeout(&self.settings).or_else(|| {
            matches!(e.row.slot(), Slot::Service(_)).then(|| std::time::Duration::from_mins(1))
        });
        let arr = Arr {
            client: &self.state.servarr,
            server: &server,
            timeout,
        };
        if truthy(server.get("tagRequests")) {
            self.requester_tag(&arr, e, &mut tags).await?;
        }
        let seasons = if selection {
            Vec::new()
        } else {
            let numbers: Vec<i64> = e.row.seasons.iter().map(|s| s.season_number).collect();
            crate::mapping::sonarr_seasons(db, media.tmdb_id, &numbers)
                .await
                .unwrap_or(numbers)
        };
        let options = SeriesOptions {
            quality_profile: profile,
            language_profile: language,
            metadata_language: crate::sonarrmeta::chosen_metadata_language(
                &server,
                anime,
                e.row.metadata_language_id.filter(|_| overrides),
            ),
            root_folder: root,
            title: series.get("name").cloned().unwrap_or(Value::Null),
            tvdb_id,
            seasons,
            episode_tvdb_ids: selection.then(|| e.row.episodes.iter().map(|x| x.tvdb_id).collect()),
            season_folder: field("enableSeasonFolders"),
            series_type,
            tags,
            monitor_new_items: if selection {
                Value::from("none")
            } else {
                field("monitorNewItems")
            },
            search_now: !truthy(server.get("preventSearch")),
        };
        self.spawn_series_add(e.clone(), server, options, media, timeout);
        tracing::info!("Sent request to Sonarr");
        Ok(false)
    }

    /// The background `addSeries` of `sendToSonarr` and what follows it.
    fn spawn_series_add(
        &self,
        mut snapshot: Entity,
        server: Value,
        options: SeriesOptions,
        media: MediaRow,
        timeout: Option<std::time::Duration>,
    ) {
        let lc = self.clone();
        let delivery = matches!(snapshot.row.slot(), Slot::Service(_))
            .then(|| lc.state.sends.delivery(snapshot.row.id));
        tokio::spawn(async move {
            let arr = Arr {
                client: &lc.state.servarr,
                server: &server,
                timeout,
            };
            // One add at a time for a request, or the parts of an older and
            // a newer one mix in Sonarr.
            let turn = lc.state.sends.turn(snapshot.row.id);
            let _turn = turn.lock().await;
            if lc.superseded(&snapshot) {
                log_superseded(&snapshot, None);
                return;
            }
            let _server = Self::delivery_guard(&snapshot).await;
            let series_turn = arr.series_turn(&options).await;
            let closed = lc.closed_by_now(&mut snapshot).await;
            if matches!(closed, Ok(true)) {
                return;
            }
            let tmdb_id = media.tmdb_id;
            let result = async {
                closed?;
                let aired = crate::episodeorder::Tvdb(&lc.state.outbound);
                let SeriesAdded {
                    series: added,
                    left_out_seasons,
                } = arr.add_series_locked(&options, &aired, series_turn).await?;
                lc.record_service(&snapshot, &server, &added).await?;
                let mut entity = snapshot.clone();
                if !left_out_seasons.is_empty() {
                    let order = crate::episodeorder::other_order(&added)
                        .unwrap_or(crate::episodeorder::OFFICIAL);
                    lc.fail_left_out_seasons(&entity, tmdb_id, &left_out_seasons, order)
                        .await?;
                }
                if !entity.row.episodes.is_empty() && truthy(added.get("id")) {
                    let episodes = arr
                        .episodes(added.get("id").unwrap_or(&Value::Null))
                        .await?;
                    let now = crate::clock::now_millis();
                    let prevent = truthy(server.get("preventSearch"));
                    for child in &mut entity.row.episodes {
                        // One Sonarr doesn't list stays APPROVED, as the
                        // approval leaves it (this copy may predate that).
                        // Should the order the series uses leave it out,
                        // the episode sync marks it FAILED once two runs in
                        // a row miss it: this one list may be partial.
                        let Some(found) = episodes.iter().find(|x| {
                            x.get("tvdbId").and_then(Value::as_i64) == Some(child.tvdb_id)
                        }) else {
                            child.status = APPROVED;
                            continue;
                        };
                        let has_file = truthy(found.get("hasFile"));
                        child.status = if has_file { COMPLETED } else { APPROVED };
                        if !prevent && !has_file && crate::arr::aired(found, now) {
                            child.search_triggered_at = Some(crate::clock::Utc::now().iso_string());
                        }
                    }
                    lc.write(&mut entity, false).await?;
                    let rolling = matches!(
                        entity.row.episode_selection_type.as_deref(),
                        Some("after" | "watchAhead")
                    );
                    let ended = js_string(added.get("status")).to_lowercase() == "ended";
                    let may_complete = !rolling
                        || (entity.row.episode_selection_type.as_deref() == Some("after") && ended);
                    if may_complete && episodes_done(&entity.row.episodes) == EpisodesDone::Complete
                    {
                        entity.row.status = COMPLETED;
                        lc.save_unless_outdated(&mut entity).await?;
                    }
                }
                anyhow::Ok(())
            }
            .await;
            if let Err(err) = result {
                if lc.superseded(&snapshot) {
                    log_superseded(&snapshot, Some(&err));
                    return;
                }
                tracing::warn!("Something went wrong sending series request to Sonarr, marking status as FAILED: {err:#}");
                let mut failed = snapshot;
                match lc.mark_failed_quietly(&mut failed).await {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(err) => tracing::error!("Failed to mark request as FAILED: {err:#}"),
                }
                lc.send_request_notification(&failed, media, Kind::MediaFailed);
            }
            drop(delivery);
        });
    }

    /// Mark `FAILED` the request's seasons whose aired seasons (as
    /// `resolveSonarrSeasons` maps them) the `order` the series uses in
    /// Sonarr leaves out entirely (`left_out`): nothing of them was
    /// monitored, and waiting for them would keep the request open for
    /// good. The request completes once its other seasons are available.
    ///
    /// `e` is the background add's copy of the request, older than what
    /// the approval wrote since, so only those rows are written.
    async fn fail_left_out_seasons(
        &self,
        e: &Entity,
        tmdb_id: i64,
        left_out: &[i64],
        order: &str,
    ) -> Result<()> {
        let mut ids = Vec::new();
        let mut numbers = Vec::new();
        for season in &e.row.seasons {
            let number = season.season_number;
            let mapped = crate::mapping::sonarr_seasons(&self.state.db, tmdb_id, &[number])
                .await
                .unwrap_or_else(|_| vec![number]);
            if season_left_out(&mapped, left_out) {
                ids.push(season.id);
                numbers.push(number);
            }
        }
        if fail_season_rows(&self.state.db, &ids).await? == 0 {
            return Ok(());
        }
        if let (Slot::Service(id), Some(media_id)) = (e.row.slot(), e.row.media_id) {
            // The approval marked them processing; nothing will come. Another
            // request may be adding its seasons to the row.
            let _guard = REQUEST_LOCK.lock().await;
            let media = self.state.db.media_by_ids(&[media_id], false).await?.pop();
            let row = media.as_ref().and_then(|m| m.service(id));
            if let Some((sql, binds)) =
                row.and_then(|row| serviceslot::release(media_id, row, Some(&numbers)))
            {
                self.state.db.execute(&sql, &binds).await?;
            }
        }
        tracing::warn!(
            "Season(s) {} of request {} have no episodes in the {order} episode order the series uses in Sonarr, so Sonarr can't download them; marked FAILED",
            numbers
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            e.row.id
        );
        Ok(())
    }
}

/// The status row of labelled server `server_id` starts waiting for what
/// `row` requested there, with the title's id and slug on it (`external`)
/// once that has it.
///
/// Only while the stored request is approved: declined, deleted or
/// completed in the meantime, or its server deleted, nothing waits.
async fn await_copy(
    db: &Db,
    row: &RequestRow,
    media_id: i64,
    server_id: i64,
    external: Option<(Option<i64>, Option<String>)>,
) -> Result<()> {
    let mut tx = Tx::begin(db).await?;
    let exec = &mut Exec::Tx(&mut tx);
    mark_awaited(exec, row, media_id, server_id, external).await?;
    tx.commit().await
}

/// [`await_copy`] in an open transaction.
async fn mark_awaited(
    exec: &mut Exec<'_>,
    row: &RequestRow,
    media_id: i64,
    server_id: i64,
    external: Option<(Option<i64>, Option<String>)>,
) -> Result<()> {
    let approved = exec
        .scalar(
            r#"SELECT COUNT(*) FROM "media_request" WHERE "id" = ?1 AND "status" = ?2"#,
            &[Bind::Int(row.id), Bind::Int(APPROVED)],
        )
        .await?;
    if approved == 0 {
        return Ok(());
    }
    let seasons: Vec<i64> = row.seasons.iter().map(|s| s.season_number).collect();
    serviceslot::mark_processing(exec, media_id, server_id, &seasons, external).await
}

/// An older selection's send ended, or was left out, after the request was
/// replaced.
fn log_superseded(e: &Entity, err: Option<&anyhow::Error>) {
    let id = e.row.id;
    if let Some(err) = err {
        tracing::warn!("Sending an earlier selection of request {id} to Sonarr failed; the request was replaced since and keeps its status: {err:#}");
    } else {
        tracing::info!("Request {id} was replaced; its earlier selection isn't sent to Sonarr");
    }
}

/// Mark `FAILED` the season rows `ids` that are still `APPROVED`, in one
/// statement that touches nothing else; how many changed.
async fn fail_season_rows(db: &Db, ids: &[i64]) -> Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    let list = ids
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    db.execute(
        &format!(
            r#"UPDATE "season_request" SET "status" = ?1, "updatedAt" = CURRENT_TIMESTAMP WHERE "status" = ?2 AND "id" IN ({list})"#
        ),
        &[Bind::Int(FAILED), Bind::Int(APPROVED)],
    )
    .await
}

/// Whether a requested season is out of reach: Sonarr's order leaves out
/// each aired season it maps to (`mapped`).
fn season_left_out(mapped: &[i64], left_out: &[i64]) -> bool {
    !mapped.is_empty() && mapped.iter().all(|s| left_out.contains(s))
}

/// Where a request's episodes stand: each one downloaded (`COMPLETED`) or
/// out of reach (`FAILED`, as an episode the order the series uses in
/// Sonarr leaves out is).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpisodesDone {
    /// Some are still to be downloaded.
    Pending,
    /// Each one is downloaded or out of reach, and not all are out of
    /// reach (no episodes at all count as complete).
    Complete,
    /// Every one is out of reach.
    AllFailed,
}

/// Where `episodes` stand.
#[must_use]
pub fn episodes_done(episodes: &[EpisodeRequestRow]) -> EpisodesDone {
    if !episodes.is_empty() && episodes.iter().all(|e| e.status == FAILED) {
        EpisodesDone::AllFailed
    } else if episodes
        .iter()
        .all(|e| e.status == COMPLETED || e.status == FAILED)
    {
        EpisodesDone::Complete
    } else {
        EpisodesDone::Pending
    }
}

/// `S01E02` for a requested episode.
#[must_use]
pub fn episode_code(e: &EpisodeRequestRow) -> String {
    format!("S{:02}E{:02}", e.season_number, e.episode_number)
}

/// The first few of `codes` for a log line.
#[must_use]
pub fn listed(codes: &[String]) -> String {
    const SHOWN: usize = 10;
    let shown = codes
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    match codes.len() {
        1 => format!("Episode {shown}"),
        n if n <= SHOWN => format!("Episodes {shown}"),
        n => format!("Episodes {shown} and {} more", n - SHOWN),
    }
}

/// Log the requested episodes (`codes`) marked `FAILED` in one line.
///
/// The `order` the series uses in Sonarr leaves them out, so Sonarr can't
/// download them and waiting for them would keep the request open for
/// good.
pub fn log_out_of_order(request_id: i64, order: &str, codes: &[String]) {
    if codes.is_empty() {
        return;
    }
    let (verb, them) = if codes.len() == 1 {
        ("is", "it")
    } else {
        ("are", "them")
    };
    tracing::warn!(
        "{} of request {request_id} {verb} not in the {order} episode order the series uses in Sonarr, so Sonarr can't download {them}; marked FAILED",
        listed(codes)
    );
}

/// The writes of a save, in one transaction as `TypeORM`'s cascaded
/// save runs them, for requests decided together in the same one; which of
/// the request rows changed. Without `with_row` only the seasons and
/// episodes are saved (their own repositories' `save`), leaving the request
/// rows as they are.
async fn write_requests(db: &Db, group: &mut [Entity], with_row: bool) -> Result<Vec<bool>> {
    let mut stored = Vec::with_capacity(group.len());
    for e in &*group {
        stored.push(db.request_by_id(e.row.id).await?);
    }
    let mut changed = Vec::with_capacity(group.len());
    let mut tx = Tx::begin(db).await?;
    for (e, current) in group.iter().zip(&stored) {
        changed.push(match current {
            Some(current) => write_rows(&mut Exec::Tx(&mut tx), e, current, with_row).await?,
            None => false,
        });
    }
    tx.commit().await?;
    for (e, current) in group.iter_mut().zip(&stored) {
        if current.is_some() {
            reload_dates(db, e, with_row).await?;
        }
    }
    Ok(changed)
}

/// These entities to read only.
fn as_shared<'a>(group: &'a [&mut Entity]) -> Vec<&'a Entity> {
    group.iter().map(|e| &**e).collect()
}

/// The dates `TypeORM` reads back after a save.
async fn reload_dates(db: &Db, e: &mut Entity, with_row: bool) -> Result<()> {
    if let Some(fresh) = db.request_by_id(e.row.id).await? {
        if with_row {
            e.row.updated_at = fresh.updated_at;
        }
        for season in &mut e.row.seasons {
            if let Some(f) = fresh.seasons.iter().find(|s| s.id == season.id) {
                season.updated_at.clone_from(&f.updated_at);
            }
        }
        for episode in &mut e.row.episodes {
            if let Some(f) = fresh.episodes.iter().find(|x| x.id == episode.id) {
                episode.updated_at.clone_from(&f.updated_at);
                episode
                    .search_triggered_at
                    .clone_from(&f.search_triggered_at);
            }
        }
    }
    Ok(())
}

/// `updateParentStatus`, in one transaction as Node's nested one
/// (`withNestedTransaction`): a failure leaves none of its writes.
async fn update_parent_status(db: &Db, e: &mut Entity) -> Result<()> {
    let Some(media_id) = e.row.media_id else {
        return Ok(());
    };
    let Some(media) = db.media_by_ids(&[media_id], true).await?.pop() else {
        tracing::error!("Media data not found");
        return Ok(());
    };
    let slot = e.row.slot();
    // The media row and its seasons describe the default and 4K copies; a
    // service request only moves its own seasons and its server's row.
    let shared = !matches!(slot, Slot::Service(_));
    let four = slot == Slot::Uhd;
    let column = if four { "status4k" } else { "status" };
    let current = media.status_in(slot);
    let cascades = media.media_type == "tv" && matches!(e.row.status, DECLINED | APPROVED);
    let mut stored = if cascades || (!shared && e.row.status == APPROVED) {
        db.request_by_id(e.row.id).await?
    } else {
        None
    };
    // A scan can also complete after the last send check, before this lock.
    if !shared && e.row.status == APPROVED {
        match stored.as_ref() {
            None => return Ok(()),
            Some(row) if matches!(row.status, DECLINED | COMPLETED) => {
                e.row = row.clone();
                return Ok(());
            }
            Some(_) => {}
        }
        if !cascades {
            stored = None;
        }
    }
    let mut tx = Tx::begin(db).await?;
    let exec = &mut Exec::Tx(&mut tx);
    if let (Slot::Service(id), APPROVED) = (slot, e.row.status) {
        mark_awaited(exec, &e.row, media_id, id, None).await?;
    }
    // A blocklisted title stays blocklisted whatever becomes of its old
    // requests. Removing the blocklist entry lifts it, or a scan that finds
    // files.
    if shared
        && e.row.status == APPROVED
        && !matches!(
            current,
            M_AVAILABLE | M_PARTIAL | M_PROCESSING | M_BLOCKLISTED
        )
    {
        set_media_status(exec, media_id, four, M_PROCESSING).await?;
    }
    if shared
        && media.media_type == "movie"
        && e.row.status == DECLINED
        && !matches!(current, M_DELETED | M_BLOCKLISTED)
    {
        set_media_status(exec, media_id, four, M_UNKNOWN).await?;
    }
    if media.media_type == "tv" && e.row.status == DECLINED {
        if shared && current == M_PENDING {
            let others = exec
                .scalar(
                    &format!(
                        r#"SELECT COUNT(*) FROM "media_request" r WHERE r."mediaId" = ?1 AND r."status" = ?2 AND {} AND r."id" != ?3"#,
                        slot.sql("r")
                    ),
                    &[Bind::Int(media_id), Bind::Int(PENDING), Bind::Int(e.row.id)],
                )
                .await?;
            if others == 0 {
                set_media_status(exec, media_id, four, M_UNKNOWN).await?;
            }
        }
        for season in &mut e.row.seasons {
            season.status = DECLINED;
            let actual = media
                .seasons
                .iter()
                .find(|s| s.season_number == season.season_number);
            if let Some(actual) = actual.filter(|_| shared) {
                if media.season_status_in(slot, season.season_number) == Some(M_PENDING) {
                    let others = exec
                        .scalar(
                            &format!(
                                r#"SELECT COUNT(DISTINCT r."id") FROM "media_request" r LEFT JOIN "season_request" s ON s."requestId" = r."id" WHERE r."mediaId" = ?1 AND r."id" != ?2 AND {} AND r."status" NOT IN (3, 5) AND s."seasonNumber" = ?3"#,
                                slot.sql("r")
                            ),
                            &[Bind::Int(media_id), Bind::Int(e.row.id), Bind::Int(season.season_number)],
                        )
                        .await?;
                    if others == 0 {
                        exec.execute(
                            &format!(r#"UPDATE "season" SET "{column}" = ?1, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2"#),
                            &[Bind::Int(M_UNKNOWN), Bind::Int(actual.id)],
                        )
                        .await?;
                    }
                }
            }
        }
        for episode in &mut e.row.episodes {
            episode.status = DECLINED;
        }
    }
    if media.media_type == "tv" && e.row.status == APPROVED {
        for season in &mut e.row.seasons {
            season.status = APPROVED;
        }
        for episode in &mut e.row.episodes {
            episode.status = APPROVED;
        }
    }
    if let Some(stored) = &stored {
        write_rows(exec, e, stored, false).await?;
    }
    tx.commit().await?;
    if stored.is_some() {
        reload_dates(db, e, false).await?;
    }
    Ok(())
}

/// The subscriber's `afterRemove` (`handleRemoveParentUpdate`) for a
/// request that was just deleted.
///
/// The media's status in that quality falls back when no active request
/// is left (`DELETED` when one had completed), unless it is available or
/// blocklisted, and seasons only this request asked for go back to
/// `UNKNOWN`. A service request leaves the media and its seasons as they
/// are, and doesn't count for the others: only its server's status row
/// stops waiting for what it asked for.
///
/// Node runs the hook inside `remove`'s transaction, so this only reads
/// (before that transaction opens, leaving out the requests the remove
/// deletes, `removed` by id) and returns the statements for the caller
/// to run in it after the delete.
///
/// # Errors
///
/// Fails on database errors or when the media row is gone.
pub async fn after_remove(
    db: &Db,
    e: &Entity,
    removed: &[i64],
) -> Result<Vec<(String, Vec<Bind>)>> {
    let media_id = e.row.media_id.context("Media data not found")?;
    let slot = e.row.slot();
    let media = db
        .media_by_ids(&[media_id], true)
        .await?
        .pop()
        .context("Media data not found")?;
    let (going, requests): (Vec<_>, Vec<_>) = db
        .requests_of_media(media_id)
        .await?
        .into_iter()
        .partition(|r| r.id == e.row.id || removed.contains(&r.id));
    let active = |r: &RequestRow| r.status != COMPLETED && r.status != DECLINED;
    if let Slot::Service(id) = slot {
        // Requests deleted together each get this same statement: worked
        // out one by one, the last would bring the others' seasons back.
        let of_slot = |list: &[RequestRow], only_active: bool| -> Vec<RequestRow> {
            list.iter()
                .filter(|r| r.slot() == slot && (!only_active || active(r)))
                .cloned()
                .collect()
        };
        let left = of_slot(&requests, true);
        let released = media
            .service(id)
            .and_then(|row| released_copy(&media, row, &of_slot(&going, false), &left));
        return Ok(released.into_iter().collect());
    }
    let fallback = |slot: Slot| -> Option<i64> {
        let current = media.status_in(slot);
        let has_active = requests.iter().any(|r| r.slot() == slot && active(r));
        if has_active || matches!(current, M_AVAILABLE | M_PARTIAL | M_BLOCKLISTED) {
            return None;
        }
        let had_completed = requests
            .iter()
            .any(|r| r.slot() == slot && r.status == COMPLETED);
        Some(if had_completed { M_DELETED } else { M_UNKNOWN }).filter(|s| *s != current)
    };
    let mut writes = Vec::new();
    let status = fallback(Slot::Standard);
    let status4k = fallback(Slot::Uhd);
    if status.is_some() || status4k.is_some() {
        writes.push((
            String::from(
                r#"UPDATE "media" SET "status" = COALESCE(?1, "status"), "status4k" = COALESCE(?2, "status4k"), "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?3"#,
            ),
            vec![Bind::OptInt(status), Bind::OptInt(status4k), Bind::Int(media_id)],
        ));
    }
    if media.media_type == "tv" {
        let four = slot == Slot::Uhd;
        let numbers: Vec<i64> = e
            .row
            .seasons
            .iter()
            .map(|s| s.season_number)
            .chain(e.row.episodes.iter().map(|x| x.season_number))
            .collect();
        let still_active: Vec<i64> = requests
            .iter()
            .filter(|r| r.slot() == slot && active(r))
            .flat_map(|r| {
                r.seasons
                    .iter()
                    .map(|s| s.season_number)
                    .chain(r.episodes.iter().map(|x| x.season_number))
            })
            .collect();
        let column = if four { "status4k" } else { "status" };
        for season in &media.seasons {
            let current = if four { season.status4k } else { season.status };
            if numbers.contains(&season.season_number)
                && !still_active.contains(&season.season_number)
                && (current == M_PENDING || current == M_PROCESSING)
            {
                writes.push((
                    format!(r#"UPDATE "season" SET "{column}" = ?1, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2"#),
                    vec![Bind::Int(M_UNKNOWN), Bind::Int(season.id)],
                ));
            }
        }
    }
    Ok(writes)
}

/// The statement that resets the status `row` of a labelled server's copy
/// once the requests `going` are deleted, `left` being the active ones that
/// stay: a movie nobody else asks for, and the seasons only they held.
fn released_copy(
    media: &MediaRow,
    row: &ServiceStatusRow,
    going: &[RequestRow],
    left: &[RequestRow],
) -> Option<(String, Vec<Bind>)> {
    if media.media_type != "tv" {
        return left
            .is_empty()
            .then(|| serviceslot::release(media.id, row, None))?;
    }
    let numbers = |requests: &[RequestRow]| -> Vec<i64> {
        requests
            .iter()
            .flat_map(|r| r.seasons.iter().map(|s| s.season_number))
            .collect()
    };
    let still = numbers(left);
    let mut gone = numbers(going);
    gone.retain(|n| !still.contains(n));
    serviceslot::release(media.id, row, Some(&gone))
}

/// The statements of a request save against the row as stored
/// (`current`): the row when its status or modifier changed (and
/// `with_row`), then the seasons and episodes whose status changed;
/// whether the row was written.
async fn write_rows(
    exec: &mut Exec<'_>,
    e: &Entity,
    current: &RequestRow,
    with_row: bool,
) -> Result<bool> {
    let row_changed = with_row
        && (current.status != e.row.status || current.modified_by_id != e.row.modified_by_id);
    if row_changed {
        exec.execute(
            r#"UPDATE "media_request" SET "status" = ?1, "modifiedById" = ?2, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?3"#,
            &[Bind::Int(e.row.status), Bind::OptInt(e.row.modified_by_id), Bind::Int(e.row.id)],
        )
        .await?;
    }
    for season in &e.row.seasons {
        let before = current.seasons.iter().find(|s| s.id == season.id);
        if before.is_some_and(|b| b.status != season.status) {
            exec.execute(
                r#"UPDATE "season_request" SET "status" = ?1, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2"#,
                &[Bind::Int(season.status), Bind::Int(season.id)],
            )
            .await?;
        }
    }
    for episode in &e.row.episodes {
        let before = current.episodes.iter().find(|x| x.id == episode.id);
        if before.is_some_and(|b| {
            b.status != episode.status || b.search_triggered_at != episode.search_triggered_at
        }) {
            exec.execute(
                &format!(
                    r#"UPDATE "episode_request" SET "status" = ?1, "searchTriggeredAt" = {}, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2"#,
                    if episode.search_triggered_at.is_some() { "CURRENT_TIMESTAMP" } else { "NULL" }
                ),
                &[Bind::Int(episode.status), Bind::Int(episode.id)],
            )
            .await?;
        }
    }
    Ok(row_changed)
}

/// Save a media row's status column.
async fn set_media_status(
    exec: &mut Exec<'_>,
    media_id: i64,
    four_k: bool,
    status: i64,
) -> Result<()> {
    let column = if four_k { "status4k" } else { "status" };
    exec.execute(
        &format!(
            r#"UPDATE "media" SET "{column}" = ?1, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?2"#
        ),
        &[Bind::Int(status), Bind::Int(media_id)],
    )
    .await?;
    Ok(())
}

/// `Number(date.slice(0, 4))`.
fn js_year(date: &str) -> Value {
    let head: String = date.chars().take(4).collect();
    if head.trim().is_empty() {
        return Value::from(0);
    }
    head.trim().parse::<i64>().map_or(Value::Null, Value::from)
}

/// `sanitizeDisplayName`: NFD with the combining diacritics (U+0300 to
/// U+036F) dropped, spaces to hyphens, anything else outside `[a-z0-9-]`
/// (any case) dropped, hyphens collapsed and trimmed.
pub(crate) fn sanitize_display_name(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let mut out = String::new();
    let mut last_space = false;
    for base in name.nfd().filter(|c| !('\u{300}'..='\u{36f}').contains(c)) {
        if base.is_whitespace() {
            if !last_space {
                out.push('-');
            }
            last_space = true;
            continue;
        }
        last_space = false;
        if base.is_ascii_alphanumeric() || base == '-' {
            out.push(base);
        }
    }
    let mut collapsed = String::new();
    for c in out.chars() {
        if c == '-' && collapsed.ends_with('-') {
            continue;
        }
        collapsed.push(c);
    }
    collapsed.trim_matches('-').to_owned()
}

/// An event's text, naming the copies its request is for:
/// `Movie Request Approved (Dub)`.
fn labelled_event(text: String, label: Option<&str>) -> String {
    match label {
        Some(label) => format!("{text} ({label})"),
        None => text,
    }
}

/// The subject, message and poster of a request notification.
fn fill_title(payload: &mut Payload, title: &Value, name_key: &str, date_key: &str) {
    let name = js_string(title.get(name_key)).into_owned();
    let date = title
        .get(date_key)
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty());
    payload.subject = match date {
        Some(d) => format!("{name} ({})", d.chars().take(4).collect::<String>()),
        None => name,
    };
    let overview = title.get("overview").and_then(Value::as_str).unwrap_or("");
    payload.message = Some(truncate(overview));
    payload.image = Some(format!(
        "https://image.tmdb.org/t/p/w600_and_h900_bestv2{}",
        js_string(title.get("poster_path"))
    ));
}

/// lodash `truncate(text, { length: 500, separator: /\s/, omission: '…' })`.
#[must_use]
pub fn truncate(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 500 {
        return text.to_owned();
    }
    let end = 499;
    let mut result: Vec<char> = chars.get(..end).map(<[char]>::to_vec).unwrap_or_default();
    let next_is_space = chars.get(end).is_some_and(|c| c.is_whitespace());
    if !next_is_space {
        if let Some(cut) = result.iter().rposition(|c| c.is_whitespace()) {
            result.truncate(cut);
        }
    }
    let mut out: String = result.into_iter().collect();
    out.push('…');
    out
}

/// Whether a completed series request is told available, given the season
/// numbers (`available`) the title has available in its quality: each
/// requested season Sonarr can download is available, or each requested
/// episode is downloaded or out of reach (`FAILED`) with one downloaded.
fn series_ready(row: &RequestRow, available: &[i64]) -> bool {
    if row.episodes.is_empty() {
        let mut wanted = row.seasons.iter().filter(|s| s.status != FAILED).peekable();
        wanted.peek().is_some() && wanted.all(|s| available.contains(&s.season_number))
    } else {
        episodes_done(&row.episodes) == EpisodesDone::Complete
    }
}

/// What a request available all the same couldn't get, for its
/// notification: the requested episodes or seasons marked `FAILED`, which
/// the episode order the series uses in Sonarr leaves out.
fn unavailable_extra(row: &RequestRow) -> Option<(String, String)> {
    let episodes: Vec<(i64, i64)> = row
        .episodes
        .iter()
        .filter(|x| x.status == FAILED)
        .map(|x| (x.season_number, x.episode_number))
        .collect();
    if !episodes.is_empty() {
        return Some((
            String::from("Unavailable Episodes"),
            episode_ranges(&episodes),
        ));
    }
    let seasons: Vec<i64> = row
        .seasons
        .iter()
        .filter(|s| s.status == FAILED)
        .map(|s| s.season_number)
        .collect();
    (!seasons.is_empty()).then(|| (String::from("Unavailable Seasons"), season_ranges(&seasons)))
}

/// The longest an extra field's list runs before the rest is counted: with
/// the count it stays under the 1024 characters of a Discord embed field.
const EXTRA_MAX: usize = 980;

/// Runs of consecutive numbers, sorted: first and last of each.
fn runs<K: Ord + Copy>(items: &[(K, i64)]) -> Vec<(K, i64, i64)> {
    let mut sorted = items.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut runs: Vec<(K, i64, i64)> = Vec::new();
    for (key, number) in sorted {
        if let Some(run) = runs
            .last_mut()
            .filter(|run| run.0 == key && run.2 + 1 == number)
        {
            run.2 = number;
        } else {
            runs.push((key, number, number));
        }
    }
    runs
}

/// Episodes (season, number) as `S01E03–E07, S02E01`, capped.
fn episode_ranges(episodes: &[(i64, i64)]) -> String {
    let parts: Vec<(String, i64)> = runs(episodes)
        .into_iter()
        .map(|(season, first, last)| {
            let text = if first == last {
                format!("S{season:02}E{first:02}")
            } else {
                format!("S{season:02}E{first:02}–E{last:02}")
            };
            (text, last - first + 1)
        })
        .collect();
    capped(&parts, ("episode", "episodes"))
}

/// Season numbers as `1–3, 5`, capped.
fn season_ranges(seasons: &[i64]) -> String {
    let numbered: Vec<((), i64)> = seasons.iter().map(|s| ((), *s)).collect();
    let parts: Vec<(String, i64)> = runs(&numbered)
        .into_iter()
        .map(|((), first, last)| {
            let text = if first == last {
                first.to_string()
            } else {
                format!("{first}–{last}")
            };
            (text, last - first + 1)
        })
        .collect();
    capped(&parts, ("season", "seasons"))
}

/// `parts` (text and how many items it stands for) joined with commas up
/// to [`EXTRA_MAX`], the items left over counted: `… and 12 more episodes`.
fn capped(parts: &[(String, i64)], (one, many): (&str, &str)) -> String {
    let mut out = String::new();
    for (i, (text, _)) in parts.iter().enumerate() {
        if !out.is_empty() && out.len() + 2 + text.len() > EXTRA_MAX {
            let rest: i64 = parts.iter().skip(i).map(|(_, n)| n).sum();
            let noun = if rest == 1 { one } else { many };
            return format!("{out} and {rest} more {noun}");
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(text);
    }
    out
}

/// `Requested Episodes` or `Requested Seasons` for a TV notification: each
/// of them, or their ranges when that list is too long for a Discord field.
fn requested_extra(row: &RequestRow) -> (String, String) {
    let code = |s: i64, e: i64| format!("S{s:02}E{e:02}");
    let fitting = |list: Vec<String>, ranges: String| {
        let list = list.join(", ");
        if list.len() > notify::agents::DISCORD_VALUE_MAX {
            ranges
        } else {
            list
        }
    };
    if row.episodes.is_empty() {
        let seasons: Vec<i64> = row.seasons.iter().map(|s| s.season_number).collect();
        (
            String::from("Requested Seasons"),
            fitting(
                seasons.iter().map(i64::to_string).collect(),
                season_ranges(&seasons),
            ),
        )
    } else {
        let value = match row.episode_selection_type.as_deref() {
            Some("after") => {
                let first = row.episodes.first();
                format!(
                    "{} onward",
                    code(
                        first.map_or(0, |x| x.season_number),
                        first.map_or(0, |x| x.episode_number)
                    )
                )
            }
            Some("watchAhead") => format!("Keep {} ahead", row.watch_ahead_count.unwrap_or(10)),
            _ => {
                let episodes: Vec<(i64, i64)> = row
                    .episodes
                    .iter()
                    .map(|x| (x.season_number, x.episode_number))
                    .collect();
                fitting(
                    episodes.iter().map(|(s, e)| code(*s, *e)).collect(),
                    episode_ranges(&episodes),
                )
            }
        };
        (String::from("Requested Episodes"), value)
    }
}

/// The configured server for a request: the default for its quality, or
/// the request's override when that is a server of the same quality. A
/// labelled server only takes the requests for its own copy, and those go
/// nowhere else.
/// The flag says whether the request's own root folder, profiles and tags
/// apply: an override id that isn't a server of this quality falls back to
/// the default server and its settings.
fn pick_server(
    servers: &[Value],
    server_id: Option<i64>,
    slot: Slot,
    request_id: i64,
) -> Option<(Value, bool)> {
    if let Slot::Service(id) = slot {
        return serviceslot::labelled(servers, id).map(|s| (s.clone(), true));
    }
    let is4k = slot == Slot::Uhd;
    let same_quality = |s: &Value| {
        s.get("is4k").and_then(Value::as_bool) == Some(is4k) && !serviceslot::opted_in(s)
    };
    let default = servers
        .iter()
        .find(|s| truthy(s.get("isDefault")) && same_quality(s))
        .cloned();
    let Some(id) = server_id.filter(|id| *id >= 0) else {
        return default.map(|s| (s, true));
    };
    let has_id = |s: &Value| s.get("id").and_then(Value::as_i64) == Some(id);
    if default.as_ref().is_some_and(has_id) {
        return default.map(|s| (s, true));
    }
    if let Some(server) = servers.iter().find(|s| has_id(s) && same_quality(s)) {
        let name = server.get("name").and_then(Value::as_str).unwrap_or("");
        tracing::info!("Request {request_id} has an override server: {name}");
        return Some((server.clone(), true));
    }
    let quality = if is4k { "4K" } else { "non-4K" };
    tracing::warn!(
        "Request {request_id} server ID {id} is not a configured {quality} server, falling back to the default server"
    );
    default.map(|s| (s, false))
}

#[cfg(test)]
mod servicetests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_servers_must_match_the_request_quality() {
        let servers = vec![
            serde_json::json!({"id": 0, "isDefault": true, "is4k": false}),
            serde_json::json!({"id": 1, "isDefault": false, "is4k": false}),
            serde_json::json!({"id": 2, "isDefault": true, "is4k": true}),
        ];
        let id = |picked: Option<(Value, bool)>| {
            picked.map(|(s, overrides)| (s.get("id").and_then(Value::as_i64), overrides))
        };
        assert_eq!(
            id(pick_server(&servers, None, Slot::Standard, 1)),
            Some((Some(0), true))
        );
        assert_eq!(
            id(pick_server(&servers, None, Slot::Uhd, 1)),
            Some((Some(2), true))
        );
        assert_eq!(
            id(pick_server(&servers, Some(1), Slot::Standard, 1)),
            Some((Some(1), true)),
            "an override of the same quality"
        );
        assert_eq!(
            id(pick_server(&servers, Some(1), Slot::Uhd, 1)),
            Some((Some(2), false)),
            "a non-4K server for a 4K request falls back without the overrides"
        );
        assert_eq!(
            id(pick_server(&servers, Some(9), Slot::Standard, 1)),
            Some((Some(0), false)),
            "an unknown server falls back without the overrides"
        );
    }

    #[test]
    fn labelled_servers_only_take_their_own_requests() {
        let servers = vec![
            serde_json::json!({"id": 0, "isDefault": true, "is4k": false}),
            serde_json::json!({"id": 1, "isDefault": false, "is4k": false, "buttonLabel": "Dub"}),
            serde_json::json!({"id": 2, "isDefault": false, "is4k": false}),
        ];
        let id = |server_id, slot| {
            pick_server(&servers, server_id, slot, 1)
                .map(|(s, overrides)| (s.get("id").and_then(Value::as_i64), overrides))
        };
        assert_eq!(
            id(Some(1), Slot::Service(1)),
            Some((Some(1), true)),
            "a service request goes to its server"
        );
        assert_eq!(
            id(Some(9), Slot::Service(9)),
            None,
            "a deleted server: nowhere, not the default"
        );
        assert_eq!(
            id(Some(2), Slot::Service(2)),
            None,
            "nor to a server without a label"
        );
        assert_eq!(
            id(Some(1), Slot::Standard),
            Some((Some(0), false)),
            "a standard request naming it goes to the default"
        );
    }

    #[test]
    fn episodes_settle_when_downloaded_or_out_of_reach() {
        let rows = |statuses: &[i64]| -> Vec<EpisodeRequestRow> {
            statuses
                .iter()
                .map(|status| EpisodeRequestRow {
                    status: *status,
                    ..EpisodeRequestRow::default()
                })
                .collect()
        };
        assert_eq!(
            episodes_done(&rows(&[COMPLETED, FAILED])),
            EpisodesDone::Complete,
            "the rest downloaded"
        );
        assert_eq!(
            episodes_done(&rows(&[FAILED, FAILED])),
            EpisodesDone::AllFailed,
            "nothing Sonarr can download"
        );
        assert_eq!(
            episodes_done(&rows(&[COMPLETED, APPROVED, FAILED])),
            EpisodesDone::Pending,
            "one to come"
        );
        assert_eq!(episodes_done(&[]), EpisodesDone::Complete, "none asked for");
        let child = EpisodeRequestRow {
            season_number: 21,
            episode_number: 4,
            ..EpisodeRequestRow::default()
        };
        assert_eq!(episode_code(&child), "S21E04", "code");
        let codes: Vec<String> = (1..=12).map(|n| format!("S01E{n:02}")).collect();
        assert_eq!(
            listed(codes.get(..1).unwrap_or_default()),
            "Episode S01E01",
            "one"
        );
        assert_eq!(
            listed(&codes),
            "Episodes S01E01, S01E02, S01E03, S01E04, S01E05, S01E06, S01E07, S01E08, S01E09, S01E10 and 2 more",
            "the first ten"
        );
    }
    use crate::dbtx::scratch::{self, ints, PENDING_SEASON_ONE};

    fn episode(season: i64, number: i64, status: i64) -> EpisodeRequestRow {
        EpisodeRequestRow {
            season_number: season,
            episode_number: number,
            status,
            ..EpisodeRequestRow::default()
        }
    }

    fn season(number: i64, status: i64) -> crate::db::SeasonRequestRow {
        crate::db::SeasonRequestRow {
            season_number: number,
            status,
            ..crate::db::SeasonRequestRow::default()
        }
    }

    #[test]
    fn partly_downloadable_requests_are_told_available() {
        let episodes = |list: Vec<EpisodeRequestRow>| RequestRow {
            episodes: list,
            ..RequestRow::default()
        };
        let partly = episodes(vec![
            episode(21, 40, COMPLETED),
            episode(21, 41, COMPLETED),
            episode(21, 42, FAILED),
        ]);
        assert!(series_ready(&partly, &[]), "the rest is downloaded");
        assert_eq!(
            unavailable_extra(&partly),
            Some((String::from("Unavailable Episodes"), String::from("S21E42"))),
            "says what Sonarr can't download"
        );
        let whole = episodes(vec![episode(1, 1, COMPLETED)]);
        assert!(series_ready(&whole, &[]), "all downloaded");
        assert_eq!(unavailable_extra(&whole), None, "nothing to add");
        assert!(
            !series_ready(&episodes(vec![episode(1, 1, FAILED)]), &[]),
            "none downloaded: the failure notification tells it"
        );
        assert!(
            !series_ready(
                &episodes(vec![episode(1, 1, COMPLETED), episode(1, 2, APPROVED)]),
                &[]
            ),
            "one to come"
        );
        let seasons = |list: Vec<crate::db::SeasonRequestRow>| RequestRow {
            seasons: list,
            ..RequestRow::default()
        };
        let partly = seasons(vec![season(2, COMPLETED), season(22, FAILED)]);
        assert!(
            series_ready(&partly, &[1, 2]),
            "the season Sonarr can download is available"
        );
        assert!(!series_ready(&partly, &[1]), "it isn't yet");
        assert_eq!(
            unavailable_extra(&partly),
            Some((String::from("Unavailable Seasons"), String::from("22"))),
            "the season the order leaves out"
        );
        assert!(
            !series_ready(&seasons(vec![season(22, FAILED)]), &[22]),
            "nothing Sonarr can download"
        );
        assert!(
            series_ready(
                &seasons(vec![season(1, COMPLETED), season(2, COMPLETED)]),
                &[1, 2]
            ),
            "every season"
        );
    }

    #[test]
    fn unavailable_lists_stay_short() {
        let mut episodes: Vec<(i64, i64)> = (42..=241).map(|n| (21, n)).collect();
        episodes.extend([(22, 3), (22, 1), (21, 42)]);
        assert_eq!(
            episode_ranges(&episodes),
            "S21E42–E241, S22E01, S22E03",
            "runs of a season compressed, sorted"
        );
        let scattered: Vec<(i64, i64)> = (0..600).map(|n| (1, n * 2 + 1)).collect();
        let text = episode_ranges(&scattered);
        assert!(
            text.chars().count() < 1024,
            "fits a Discord field: {} characters",
            text.chars().count()
        );
        let shown = text.split(", ").count();
        assert!(
            text.ends_with(&format!(" and {} more episodes", 600 - shown)),
            "the rest counted: {text}"
        );
        assert_eq!(season_ranges(&[5, 1, 2, 3, 22]), "1–3, 5, 22", "seasons");
        assert_eq!(
            capped(
                &[
                    (String::from("x").repeat(EXTRA_MAX), 1),
                    (String::from("y"), 1)
                ],
                ("episode", "episodes")
            ),
            format!("{} and 1 more episode", "x".repeat(EXTRA_MAX)),
            "one more"
        );
    }

    #[test]
    fn requested_lists_fit_a_discord_field() {
        let request = |last: i64| RequestRow {
            episode_selection_type: Some(String::from("range")),
            episodes: (1..=last).map(|n| episode(1, n, PENDING)).collect(),
            ..RequestRow::default()
        };
        assert_eq!(
            requested_extra(&request(3)).1,
            "S01E01, S01E02, S01E03",
            "a short list in full"
        );
        assert_eq!(requested_extra(&request(99)).1.len(), 790, "still in full");
        assert_eq!(
            requested_extra(&request(400)),
            (
                String::from("Requested Episodes"),
                String::from("S01E01–E400")
            ),
            "a long one as ranges"
        );
        let seasons = RequestRow {
            seasons: (1800..2000).map(|n| season(n, PENDING)).collect(),
            ..RequestRow::default()
        };
        assert_eq!(requested_extra(&seasons).1, "1800–1999", "and seasons");
    }

    /// The request hooks over `db`, with these settings; the directory to
    /// remove afterwards.
    fn hooks(db: &Db, tag: &str, settings: Value) -> Result<(Lc, std::path::PathBuf)> {
        let dir = std::env::temp_dir().join(format!(
            "foreseerr-lifecycle-{tag}-{}-{}",
            std::process::id(),
            crate::clock::now_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), "{}")?;
        let lc = Lc {
            state: Arc::new(AppState::for_tests(db.clone(), &dir)?),
            settings: Arc::new(Settings::from_file_value(settings, None)?),
        };
        Ok((lc, dir))
    }

    // Ported from seerr-team/seerr#3461.
    #[tokio::test]
    async fn a_request_whose_server_was_deleted_fails_or_completes() -> Result<()> {
        let scratch = scratch::sqlite("lifecycle-deleted-server").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[
                r#"UPDATE "media_request" SET "status" = 2, "serverId" = 7 WHERE "id" = 1"#,
                r#"UPDATE "season_request" SET "status" = 2 WHERE "requestId" = 1"#,
            ],
        )
        .await?;
        let (lc, dir) = hooks(db, "deleted-server", serde_json::json!({"sonarr": []}))?;
        let request = r#"SELECT "status" FROM "media_request" WHERE "id" = 1"#;

        let mut e = lc.load(1).await?.context("request 1")?;
        lc.after_update(&mut e).await;
        assert_eq!(ints(db, request).await?, [FAILED], "nothing to send it to");

        scratch::run(
            db,
            &[
                r#"UPDATE "media_request" SET "status" = 2 WHERE "id" = 1"#,
                r#"UPDATE "season" SET "status" = 5 WHERE "mediaId" = 1"#,
            ],
        )
        .await?;
        crate::tmdb::remember_title_for_tests(
            "tv",
            1399,
            "en",
            serde_json::json!({"name": "Show", "first_air_date": "2011-04-17"}),
        );
        let mut e = lc.load(1).await?.context("request 1")?;
        lc.after_update(&mut e).await;
        assert_eq!(
            ints(db, request).await?,
            [COMPLETED],
            "its season is already available"
        );
        let seasons = r#"SELECT "status" FROM "season_request" WHERE "requestId" = 1"#;
        assert_eq!(
            ints(db, seasons).await?,
            [COMPLETED],
            "and so is the season"
        );

        scratch::run(
            db,
            &[r#"UPDATE "media_request" SET "status" = 2, "serverId" = NULL WHERE "id" = 1"#],
        )
        .await?;
        let mut e = lc.load(1).await?.context("request 1")?;
        lc.after_update(&mut e).await;
        assert_eq!(
            ints(db, request).await?,
            [APPROVED],
            "without a server of its own it waits for a default"
        );
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn left_out_seasons_are_failed_alone() -> Result<()> {
        let scratch = scratch::sqlite("lifecycle-left-out").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[
                r#"UPDATE "media_request" SET "status" = 2 WHERE "id" = 1"#,
                r#"UPDATE "season_request" SET "status" = 2 WHERE "requestId" = 1"#,
                r#"INSERT INTO "season_request" ("seasonNumber", "status", "requestId") VALUES (22, 2, 1)"#,
                r#"INSERT INTO "season_request" ("seasonNumber", "status", "requestId") VALUES (23, 1, 1)"#,
            ],
        )
        .await?;
        assert_eq!(
            fail_season_rows(db, &[2, 3]).await?,
            1,
            "only the season still approved"
        );
        let seasons =
            r#"SELECT "status" FROM "season_request" WHERE "requestId" = 1 ORDER BY "id""#;
        assert_eq!(
            ints(db, seasons).await?,
            [APPROVED, FAILED, PENDING],
            "the kept season as the approval left it"
        );
        let request = r#"SELECT "status" FROM "media_request" WHERE "id" = 1"#;
        assert_eq!(
            ints(db, request).await?,
            [APPROVED],
            "the request row untouched"
        );
        assert_eq!(fail_season_rows(db, &[]).await?, 0, "nothing to write");
        Ok(())
    }

    #[test]
    fn seasons_out_of_reach() {
        assert!(season_left_out(&[22], &[22]), "its one aired season");
        assert!(
            !season_left_out(&[21, 22], &[22]),
            "part of it can be downloaded"
        );
        assert!(season_left_out(&[3, 4], &[3, 4, 5]), "every mapped season");
        assert!(!season_left_out(&[], &[22]), "nothing mapped");
    }

    #[test]
    fn helpers() {
        assert_eq!(
            sanitize_display_name("  José Álvarez!! "),
            "Jose-Alvarez",
            "display name"
        );
        assert_eq!(
            sanitize_display_name("Kōji Šťastný"),
            "Koji-Stastny",
            "letters outside Latin-1"
        );
        assert_eq!(js_year("1999-10-15"), Value::from(1999), "year");
        assert_eq!(js_year(""), Value::from(0), "empty year");
        let long = "word ".repeat(120);
        let t = truncate(&long);
        assert!(
            t.ends_with('…') && t.chars().count() <= 500,
            "truncated at a space"
        );
        assert_eq!(truncate("short"), "short", "short text");
    }

    async fn entity(db: &Db) -> Result<Entity> {
        Ok(Entity {
            row: db.request_by_id(1).await?.context("request 1")?,
            media: None,
            requested_by: None,
            modified_by: None,
            replaced: 0,
        })
    }

    #[tokio::test]
    async fn a_failed_season_write_keeps_the_request_row() -> Result<()> {
        let scratch = scratch::sqlite("lifecycle-save").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[r#"CREATE TRIGGER "refuse_season" BEFORE UPDATE ON "season_request" BEGIN SELECT RAISE(ABORT, 'season update refused'); END"#],
        )
        .await?;
        let mut e = entity(db).await?;
        e.row.status = APPROVED;
        for season in &mut e.row.seasons {
            season.status = APPROVED;
        }
        assert!(
            write_requests(db, std::slice::from_mut(&mut e), true)
                .await
                .is_err(),
            "the season update fails"
        );
        let status = r#"SELECT "status" FROM "media_request" WHERE "id" = 1"#;
        assert_eq!(ints(db, status).await?, [PENDING], "the row rolled back");

        scratch::run(db, &[r#"DROP TRIGGER "refuse_season""#]).await?;
        let changed = write_requests(db, std::slice::from_mut(&mut e), true).await?;
        assert_eq!(changed, [true], "the row changed");
        assert_eq!(ints(db, status).await?, [APPROVED], "saved");
        let seasons = r#"SELECT "status" FROM "season_request" WHERE "requestId" = 1"#;
        assert_eq!(ints(db, seasons).await?, [APPROVED], "with its season");
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_parent_status_update_writes_nothing() -> Result<()> {
        let scratch = scratch::sqlite("lifecycle-parent").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[
                r#"UPDATE "media_request" SET "status" = 3 WHERE "id" = 1"#,
                r#"CREATE TRIGGER "refuse_season" BEFORE UPDATE ON "season_request" BEGIN SELECT RAISE(ABORT, 'season update refused'); END"#,
            ],
        )
        .await?;
        // A declined series request: the media and its season fall back
        // to unknown, and the request's season is declined.
        let mut e = entity(db).await?;
        assert!(
            update_parent_status(db, &mut e).await.is_err(),
            "the season request update fails"
        );
        let media = r#"SELECT "status" FROM "media" WHERE "id" = 1"#;
        assert_eq!(ints(db, media).await?, [M_PENDING], "media rolled back");
        let season = r#"SELECT "status" FROM "season" WHERE "mediaId" = 1"#;
        assert_eq!(ints(db, season).await?, [M_PENDING], "season rolled back");

        scratch::run(db, &[r#"DROP TRIGGER "refuse_season""#]).await?;
        let mut e = entity(db).await?;
        update_parent_status(db, &mut e).await?;
        assert_eq!(ints(db, media).await?, [M_UNKNOWN], "media updated");
        assert_eq!(ints(db, season).await?, [M_UNKNOWN], "season updated");
        let requested = r#"SELECT "status" FROM "season_request" WHERE "requestId" = 1"#;
        assert_eq!(ints(db, requested).await?, [DECLINED], "declined");
        Ok(())
    }

    /// Every column of the media rows and their seasons.
    async fn media_rows(db: &Db) -> Result<Vec<serde_json::Map<String, Value>>> {
        let mut rows = db
            .rows(r#"SELECT * FROM "media" ORDER BY "id""#, &[])
            .await?;
        rows.extend(
            db.rows(r#"SELECT * FROM "season" ORDER BY "id""#, &[])
                .await?,
        );
        Ok(rows)
    }

    #[tokio::test]
    async fn a_service_request_never_moves_the_media_row() -> Result<()> {
        let scratch = scratch::sqlite("lifecycle-service").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(db, &scratch::SERVICE_SEASON_ONE).await?;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId") VALUES (2, 'movie', 603)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "isServiceRequest", "serverId") VALUES (3, 1, 'movie', 2, 1, true, 1)"#,
                // An old date, so any write to a row shows.
                r#"UPDATE "media" SET "updatedAt" = '2020-01-01 00:00:00'"#,
                r#"UPDATE "season" SET "updatedAt" = '2020-01-01 00:00:00'"#,
            ],
        )
        .await?;
        for status in M_UNKNOWN..=M_DELETED {
            for sql in [
                format!(r#"UPDATE "media" SET "status" = {status}, "status4k" = {status}"#),
                format!(r#"UPDATE "season" SET "status" = {status}, "status4k" = {status}"#),
            ] {
                db.execute(&sql, &[]).await?;
            }
            let before = media_rows(db).await?;
            for id in [2, 3] {
                for decision in [APPROVED, DECLINED] {
                    let mut e = Entity {
                        row: db.request_by_id(id).await?.context("the request")?,
                        media: None,
                        requested_by: None,
                        modified_by: None,
                        replaced: 0,
                    };
                    e.row.status = decision;
                    update_parent_status(db, &mut e).await?;
                    assert!(
                        e.row.seasons.iter().all(|s| s.status == decision),
                        "its own seasons follow the decision"
                    );
                    assert!(
                        after_remove(db, &e, &[id]).await?.is_empty(),
                        "deleting it writes nothing"
                    );
                }
            }
            assert_eq!(media_rows(db).await?, before, "untouched at {status}");
        }
        let seasons = r#"SELECT "status" FROM "season_request" ORDER BY "requestId""#;
        assert_eq!(
            ints(db, seasons).await?,
            [PENDING, DECLINED],
            "only the service request's season was saved"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_scan_completing_before_approval_hooks_keeps_its_seasons() -> Result<()> {
        let scratch = scratch::sqlite("lifecycle-service-completed").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(db, &scratch::SERVICE_SEASON_ONE).await?;
        let mut e = Entity {
            row: db.request_by_id(2).await?.context("the request")?,
            media: None,
            requested_by: None,
            modified_by: None,
            replaced: 0,
        };
        e.row.status = APPROVED;
        scratch::run(
            db,
            &[
                r#"UPDATE "media_request" SET "status"=5 WHERE "id"=2"#,
                r#"UPDATE "season_request" SET "status"=5 WHERE "requestId"=2"#,
            ],
        )
        .await?;
        let (lc, dir) = hooks(db, "completed-before-send", serde_json::json!({}))?;
        let mut before_send = e.clone();
        assert!(lc.closed_by_now(&mut before_send).await?);
        assert_eq!(before_send.row.status, COMPLETED);
        assert!(before_send
            .row
            .seasons
            .iter()
            .any(|s| s.status == COMPLETED));
        std::fs::remove_dir_all(dir)?;
        update_parent_status(db, &mut e).await?;
        assert_eq!(e.row.status, COMPLETED);
        assert!(e.row.seasons.iter().any(|s| s.status == COMPLETED));
        assert_eq!(
            ints(
                db,
                r#"SELECT "status" FROM "season_request" WHERE "requestId"=2"#
            )
            .await?,
            [COMPLETED]
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_request_closed_with_its_server_stays_closed() -> Result<()> {
        let scratch = scratch::sqlite("lifecycle-service-retired").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(db, &scratch::SERVICE_SEASON_ONE).await?;
        // Approved and about to be sent when its server is deleted.
        let mut e = Entity {
            row: db.request_by_id(2).await?.context("the request")?,
            media: None,
            requested_by: None,
            modified_by: None,
            replaced: 0,
        };
        e.row.status = APPROVED;
        serviceslot::retire(db, "tv", 1).await?;
        update_parent_status(db, &mut e).await?;
        let seasons = r#"SELECT "status" FROM "season_request" ORDER BY "requestId""#;
        assert_eq!(ints(db, seasons).await?, [PENDING, DECLINED], "as closed");
        let rows = r#"SELECT COUNT(*) FROM "media_service_status""#;
        assert_eq!(ints(db, rows).await?, [0], "and nothing waits for it");
        Ok(())
    }

    #[tokio::test]
    async fn an_open_service_request_doesnt_hold_the_default_status() -> Result<()> {
        let scratch = scratch::sqlite("lifecycle-service-open").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(db, &scratch::SERVICE_SEASON_ONE).await?;
        // Declining the standard request: both COUNTs leave request 2 out.
        let mut e = entity(db).await?;
        e.row.status = DECLINED;
        update_parent_status(db, &mut e).await?;
        let statuses = r#"SELECT "status" FROM "media" UNION ALL SELECT "status" FROM "season""#;
        assert_eq!(
            ints(db, statuses).await?,
            [M_UNKNOWN, M_UNKNOWN],
            "the title and its season fall back"
        );

        // A completed service request isn't a copy the default server had.
        scratch::run(
            db,
            &[
                r#"UPDATE "media" SET "status" = 2"#,
                r#"UPDATE "season" SET "status" = 2"#,
                r#"UPDATE "media_request" SET "status" = 5 WHERE "id" = 2"#,
            ],
        )
        .await?;
        for (sql, binds) in after_remove(db, &e, &[1]).await? {
            db.execute(&sql, &binds).await?;
        }
        assert_eq!(
            ints(db, statuses).await?,
            [M_UNKNOWN, M_UNKNOWN],
            "unknown, not deleted"
        );
        Ok(())
    }

    /// A Sonarr that answers its `tmdb:` lookup with nothing found, and
    /// everything with a 503 once told to; its port and that switch.
    async fn lookup_sonarr() -> Result<(u16, Arc<std::sync::atomic::AtomicBool>)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let is_down = Arc::clone(&down);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0_u8; 4096];
                match stream.read(&mut buf).await {
                    Ok(n) if n > 0 => {}
                    _ => continue,
                }
                let status = if is_down.load(std::sync::atomic::Ordering::Relaxed) {
                    "503 Service Unavailable"
                } else {
                    "200 OK"
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]"
                );
                stream.write_all(reply.as_bytes()).await.ok();
            }
        });
        Ok((port, down))
    }

    #[tokio::test]
    async fn a_show_without_a_tvdb_id_fails_and_stays() -> Result<()> {
        let scratch = scratch::sqlite("lifecycle-no-tvdb").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[
                r#"UPDATE "media" SET "tmdbId" = 9200001 WHERE "id" = 1"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "is4k") VALUES (2, 1, 'tv', 1, 1, 1)"#,
                r#"INSERT INTO "watchlist" ("ratingKey", "mediaType", "title", "tmdbId", "requestedById", "mediaId") VALUES ('', 'tv', 'Show', 9200001, 1, 1)"#,
            ],
        )
        .await?;
        crate::tmdb::remember_title_for_tests(
            "tv",
            9_200_001,
            "en",
            serde_json::json!({"name": "Show", "external_ids": {"tvdb_id": null}}),
        );
        let (port, down) = lookup_sonarr().await?;
        let (lc, dir) = hooks(
            db,
            "no-tvdb",
            serde_json::json!({"sonarr": [{
                "id": 0, "name": "Sonarr", "hostname": "127.0.0.1", "port": port,
                "apiKey": "k", "isDefault": true, "is4k": false,
            }]}),
        )?;
        let request = r#"SELECT "status" FROM "media_request" ORDER BY "id""#;
        for (broken, why) in [(true, "the lookup failed"), (false, "it found nothing")] {
            down.store(broken, std::sync::atomic::Ordering::Relaxed);
            scratch::run(
                db,
                &[r#"UPDATE "media_request" SET "status" = 2 WHERE "id" = 1"#],
            )
            .await?;
            let mut e = lc.load(1).await?.context("request 1")?;
            lc.after_update(&mut e).await;
            assert_eq!(
                ints(db, request).await?,
                [FAILED, PENDING],
                "failed, to be retried, beside the other request: {why}"
            );
            assert_eq!(
                ints(db, r#"SELECT "mediaId" FROM "watchlist""#).await?,
                [1],
                "the title and its watchlist entry stay: {why}"
            );
        }
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn an_old_request_never_lifts_a_blocklist() -> Result<()> {
        let scratch = scratch::sqlite("lifecycle-blocklist").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        let media = r#"SELECT "status" FROM "media" WHERE "id" = 1"#;
        for kind in ["movie", "tv"] {
            scratch::run(
                db,
                &[
                    &format!(
                        r#"UPDATE "media" SET "mediaType" = '{kind}', "status" = 6, "status4k" = 6"#
                    ),
                    &format!(r#"UPDATE "media_request" SET "type" = '{kind}'"#),
                ],
            )
            .await?;
            for status in [APPROVED, DECLINED] {
                let mut e = entity(db).await?;
                e.row.status = status;
                update_parent_status(db, &mut e).await?;
                assert_eq!(
                    ints(db, media).await?,
                    [M_BLOCKLISTED],
                    "{kind} request to status {status}"
                );
            }
            let writes = after_remove(db, &entity(db).await?, &[]).await?;
            assert!(
                !writes
                    .iter()
                    .any(|(sql, _)| sql.contains(r#"UPDATE "media""#)),
                "{kind} request deleted"
            );
        }
        Ok(())
    }
}
