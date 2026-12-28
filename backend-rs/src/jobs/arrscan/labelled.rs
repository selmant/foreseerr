//! The scan of the labelled servers.
//!
//! A labelled server (see [`crate::serviceslot`]) holds a copy of its own,
//! so what it has goes to `media_service_status` and to the requests for
//! that copy: nothing here writes a title's `media` row or its seasons.
//! Radarr or Sonarr is the only source for such a copy, so its status is
//! worked out from scratch each time ([`new_movie`], [`new_show`]) rather
//! than kept once available.
//!
//! A title or season the server stopped pursuing, or one it doesn't have,
//! resets the row and closes the requests waiting for it. An approval
//! only reaches the server a moment later, so a list fetched in between
//! says nothing about it: those requests, and only those, that were
//! approved before the list was fetched are closed, and only after asking
//! the server for that title once more.

use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use anyhow::{anyhow, Context, Result};
use serde_json::Value;

use super::{js_string, labelled_servers, Arr, ArrRun, BUNDLE};
use crate::db::{Bind, MediaRow, RequestRow};
use crate::dbtx::Exec;
use crate::jobs::scanbase::{array_of, str_of, DELETED, PARTIAL, PROCESSING, UNKNOWN};
use crate::jobs::scanmedia::{
    find_media, insert_media, lc_of, new_movie, new_show, plan_season_resets, ProcessableSeason,
    SeasonResetPlan,
};
use crate::lifecycle::{APPROVED, COMPLETED, FAILED, PENDING};
use crate::routes::mediasave::settle_service;
use crate::serviceslot::{self, button_label, ServiceStatusRow, Slot};
use crate::sync::lock;

/// One labelled server's scan.
struct Pass<'p> {
    run: &'p ArrRun<'p>,
    server: &'p Value,
    id: i64,
    /// The media with an open request for this copy when it began.
    open: HashSet<i64>,
    /// The requests for this copy approved before its list was fetched,
    /// with their media.
    approved: Vec<(i64, i64)>,
    seen: Mutex<Seen>,
    /// It stopped answering: waiting for its timeout once per title could
    /// take hours, so the rest is left to the next scan.
    silent: AtomicBool,
}

/// The titles the server listed.
#[derive(Debug, Default)]
struct Seen {
    tmdb: HashSet<i64>,
    tvdb: HashSet<i64>,
}

/// A title as the server has it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Copy {
    tmdb_id: i64,
    tvdb_id: Option<i64>,
    row: ServiceStatusRow,
    /// The seasons the server lists, for a series; by TMDB's numbers, as
    /// all seasons here.
    listed: HashSet<i64>,
    /// A monitored series with no Sonarr season list yet.
    awaiting_listing: bool,
    /// The seasons TMDB says are still to air.
    unaired: HashSet<i64>,
}

/// The seasons (none for a movie) that `copy` shows the server no longer
/// pursues though the row `stored` still waits for them and an `approved`
/// request asked for them; `None` when nothing is given up.
///
/// A season the server doesn't list is one it can't look for, unless it is
/// still to air: that one can be listed later, so it isn't given up. Without
/// a row the approval never got to write one, which counts as waiting.
fn given_up(
    stored: Option<&ServiceStatusRow>,
    copy: &Copy,
    approved: &[RequestRow],
) -> Option<BTreeSet<i64>> {
    if approved.is_empty() {
        return None;
    }
    if approved.iter().all(|r| r.request_type == "movie") {
        let waited = stored.is_none_or(|row| row.status == PROCESSING);
        return (waited && copy.row.status == UNKNOWN).then(BTreeSet::new);
    }
    // Before the first listing even an undated season with an episode
    // count can be missing. Keep only the seasons already awaited.
    if copy.awaiting_listing {
        return None;
    }
    let seasons: BTreeSet<i64> = awaited_seasons(stored, approved)
        .into_iter()
        .filter(|n| {
            let status = copy.row.season_statuses.get(n);
            if copy.listed.contains(n) {
                status == Some(&UNKNOWN)
            } else {
                status.is_none_or(|s| *s == UNKNOWN) && !copy.unaired.contains(n)
            }
        })
        .collect();
    (!seasons.is_empty()).then_some(seasons)
}

/// The seasons `requests` still wait for, going by the row `stored`.
fn awaited_seasons(stored: Option<&ServiceStatusRow>, requests: &[RequestRow]) -> BTreeSet<i64> {
    requests
        .iter()
        .flat_map(|r| &r.seasons)
        .filter(|s| !matches!(s.status, COMPLETED | FAILED))
        .map(|s| s.season_number)
        .filter(|n| {
            stored.is_none_or(|row| {
                matches!(
                    row.season_statuses.get(n).copied(),
                    Some(PROCESSING | PARTIAL)
                )
            })
        })
        .collect()
}

/// The season `number` of TMDB as the server has it in its seasons
/// `numbers`: there once all of those are. `None` when it lists none of
/// them; one it leaves out can't come, so it isn't waited for.
fn merged_season(
    number: i64,
    numbers: &[i64],
    listed: &[ProcessableSeason],
) -> Option<ProcessableSeason> {
    listed
        .iter()
        .filter(|s| numbers.contains(&s.season_number))
        .cloned()
        .reduce(|a, b| ProcessableSeason {
            total_episodes: a.total_episodes + b.total_episodes,
            episodes: a.episodes + b.episodes,
            processing: a.processing || b.processing,
            ..a
        })
        .map(|season| ProcessableSeason {
            season_number: number,
            ..season
        })
}

/// The seasons TMDB's `show` lists that haven't aired at `now_ms`: those
/// with a date of today or later, and those it knows neither a date nor an
/// episode of.
pub(super) fn unaired_seasons(show: &Value, now_ms: i64) -> HashSet<i64> {
    const DAY_MS: i64 = 86_400_000;
    array_of(show, "seasons")
        .iter()
        .filter(|season| {
            str_of(season, "air_date")
                .and_then(crate::clock::parse_date_millis)
                .map_or_else(
                    || season.get("episode_count").and_then(Value::as_i64) == Some(0),
                    |date| date + DAY_MS > now_ms,
                )
        })
        .filter_map(|season| season.get("season_number").and_then(Value::as_i64))
        .collect()
}

/// What giving up the seasons `gone` does to the approved `requests` for a
/// copy whose title is `title_unknown` by now.
///
/// As for the default copy, except that a season that already came in stays
/// answered whatever the server lost since: a request with one is never
/// declined, it only loses the seasons it still waits for.
fn plan_closing(
    requests: &[RequestRow],
    gone: &BTreeSet<i64>,
    title_unknown: bool,
) -> SeasonResetPlan {
    let (answered, waiting): (Vec<_>, Vec<_>) = requests
        .iter()
        .cloned()
        .partition(|r| r.seasons.iter().any(|s| s.status == COMPLETED));
    let mut plan = plan_season_resets(&waiting, gone, title_unknown);
    for request in answered {
        let open: BTreeSet<i64> = request
            .seasons
            .iter()
            .filter(|s| !matches!(s.status, COMPLETED | FAILED))
            .map(|s| s.season_number)
            .filter(|n| title_unknown || gone.contains(n))
            .collect();
        let of_request = plan_season_resets(&[request], &open, false);
        plan.trim.extend(of_request.trim);
    }
    plan
}

// The cleanup itself can trim seasons and close requests. Only additional
// work invalidates the decision that the server has stopped pursuing a copy.
fn added_work(current: &[RequestRow], known: &[RequestRow], newer: &[RequestRow]) -> bool {
    current.iter().any(|r| {
        !known
            .iter()
            .chain(newer)
            .any(|before| before.id == r.id && r.seasons.iter().all(|s| before.seasons.contains(s)))
    })
}

/// Keep `copy` waiting for the seasons (or the movie) `requests` wait for
/// that it knows nothing of, all but the `given_up` ones.
fn keep_waiting(
    copy: &mut Copy,
    stored: Option<&ServiceStatusRow>,
    requests: &[RequestRow],
    given_up: Option<&BTreeSet<i64>>,
) {
    let mut waiting = false;
    for number in awaited_seasons(stored, requests) {
        let status = copy.row.season_statuses.entry(number).or_insert(UNKNOWN);
        if *status == UNKNOWN && !given_up.is_some_and(|g| g.contains(&number)) {
            *status = PROCESSING;
            waiting = true;
        }
    }
    if copy.row.status == UNKNOWN && waiting {
        copy.row.status = PROCESSING;
    }
}

/// Scan each labelled server on its own: one that can't be reached
/// stops neither the others nor the default servers' scan.
pub(super) async fn scan(run: &ArrRun<'_>) {
    let scan = run.scan;
    // One deleted since the run began has no copies any more.
    let settings = match scan.job.current_settings().await {
        Ok(settings) => settings,
        Err(e) => {
            scan.error("Reading the labelled servers failed", &e);
            return;
        }
    };
    for server in labelled_servers(&settings, run.arr) {
        // Cancelled, or another run took over.
        if scan.check().is_err() {
            return;
        }
        if let Err(e) = Pass::run(run, &server).await {
            scan.error(
                &format!(
                    "Scan of {} server {} interrupted",
                    run.arr.name(),
                    button_label(&server).unwrap_or_default()
                ),
                &e,
            );
        }
    }
}

impl<'p> Pass<'p> {
    /// Scan the labelled `server`.
    async fn run(run: &'p ArrRun<'p>, server: &'p Value) -> Result<()> {
        let scan = run.scan;
        let name = run.arr.name();
        let id = server
            .get("id")
            .and_then(Value::as_i64)
            .context("a server without an id")?;
        scan.set_current(server);
        // Before the list, so it can answer for every request in here.
        let (open, approved) = {
            // Both initial approval and retries publish their delivery
            // guard before releasing this lock.
            let _guard = crate::routes::requestcreate::REQUEST_LOCK.lock().await;
            Self::open_requests(run, id).await?
        };
        let pass = Self {
            run,
            server,
            id,
            open,
            approved,
            seen: Mutex::default(),
            silent: AtomicBool::new(false),
        };
        scan.info(&format!(
            "Beginning to process {name} server: {}",
            pass.name()
        ));
        let (path, what) = run.arr.list();
        let items = run.call(server, path, &[]).await.context(what)?;
        scan.set_total(i64::try_from(items.len()).unwrap_or(i64::MAX));
        let of_pass = &pass;
        scan.bundles(&items, BUNDLE, |item| async move {
            if let Err(e) = Box::pin(of_pass.title(&item)).await {
                scan.error(
                    &format!(
                        "Failed to process {} on {}",
                        js_string(item.get("title")),
                        of_pass.name()
                    ),
                    &e,
                );
            }
        })
        .await?;
        if items.is_empty() {
            scan.warn(&format!(
                "{name} server {} returned nothing. Its cleanup will be skipped.",
                pass.name()
            ));
            return Ok(());
        }
        pass.cleanup().await?;
        scan.info(&format!("{name} scan of {} complete", pass.name()));
        Ok(())
    }

    const fn slot(&self) -> Slot {
        Slot::Service(self.id)
    }

    /// Whether a request was approved before the list was fetched.
    fn knew(&self, request: &RequestRow) -> bool {
        self.approved.iter().any(|(id, _)| *id == request.id)
    }

    fn name(&self) -> &str {
        button_label(self.server).unwrap_or_default()
    }

    /// The media with an open request for server `id`'s copy, and the
    /// approved ones among those requests with their media.
    async fn open_requests(run: &ArrRun<'_>, id: i64) -> Result<(HashSet<i64>, Vec<(i64, i64)>)> {
        let rows = run
            .scan
            .job
            .state
            .db
            .rows(
                &format!(
                    r#"SELECT CAST(r."id" AS BIGINT) AS "id", CAST(r."mediaId" AS BIGINT) AS "mediaId", CAST(r."status" AS BIGINT) AS "status" FROM "media_request" r WHERE r."type" = ?1 AND r."status" IN ({PENDING}, {APPROVED}, {FAILED}) AND {} ORDER BY r."id" ASC"#,
                    Slot::Service(id).sql("r")
                ),
                &[Bind::Text(run.arr.media_type().to_owned())],
            )
            .await?;
        let mut open = HashSet::new();
        let mut approved = Vec::new();
        for row in &rows {
            let int = |key: &str| row.get(key).and_then(Value::as_i64);
            let (Some(request), Some(media)) = (int("id"), int("mediaId")) else {
                continue;
            };
            open.insert(media);
            if int("status") == Some(APPROVED) && !run.scan.job.state.sends.delivering(request) {
                approved.push((request, media));
            }
        }
        Ok((open, approved))
    }

    /// The title the server has under this id right now, `None` when it
    /// can't say: then nothing is reset or closed for it.
    async fn ask(&self, id: i64) -> Option<Option<Value>> {
        if self.silent.load(Ordering::Relaxed) {
            return None;
        }
        let (_, _, noun) = self.run.arr.lookup();
        match self.run.find_in(self.server, id).await {
            Ok(found) => Some(found),
            Err(e) => {
                let (label, arr) = (self.run.scan.kind.label, self.run.arr.name());
                tracing::warn!(
                    label,
                    errorMessage = %format!("{e:#}"),
                    "Could not confirm {noun} {id} against {arr} server {}. Not resetting it.",
                    self.name()
                );
                // An error status is an answer: the next title may be fine.
                if crate::outbound::no_answer(&e) && !self.silent.swap(true, Ordering::Relaxed) {
                    self.run.scan.warn(&format!(
                        "{arr} server {} stopped answering. Not resetting the titles left to check.",
                        self.name()
                    ));
                }
                None
            }
        }
    }

    /// Whether the server is still a labelled one: deleting it closed its
    /// requests and removed its rows, and nothing may bring them back.
    async fn still_labelled(&self) -> Result<bool> {
        let settings = self.run.scan.job.current_settings().await?;
        Ok(serviceslot::labelled(&labelled_servers(&settings, self.run.arr), self.id).is_some())
    }

    /// The approved requests for this copy of a title.
    async fn approved_for(&self, media_id: i64) -> Result<Vec<RequestRow>> {
        let db = &self.run.scan.job.state.db;
        let mut requests = db.requests_of_media(media_id).await?;
        requests.retain(|r| r.slot() == self.slot() && r.status == APPROVED);
        Ok(requests)
    }

    /// `item` of the server's list as the copy it is.
    async fn read_copy(&self, item: &Value) -> Result<Copy> {
        let server = self.server;
        // Never as 4K, whatever the server says: its one copy has one
        // status, and the standard columns are where it comes back.
        let (media, tmdb_id, tvdb, listed, unaired, awaiting_listing) = match self.run.arr {
            Arr::Radarr => {
                let tmdb_id = item
                    .get("tmdbId")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| anyhow!("a movie without a TMDB id"))?;
                lock(&self.seen).tmdb.insert(tmdb_id);
                let opts = ArrRun::movie_opts(server, item, false);
                let media = new_movie(tmdb_id, &opts, false);
                (media, tmdb_id, None, HashSet::new(), HashSet::new(), false)
            }
            Arr::Sonarr => {
                let tvdb = item
                    .get("tvdbId")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| anyhow!("a series without a TVDB id"))?;
                lock(&self.seen).tvdb.insert(tvdb);
                crate::episodeorder::track_order(server, item);
                let (tmdb_id, show) = self.run.show_of(item, tvdb).await?;
                lock(&self.seen).tmdb.insert(tmdb_id);
                let monitored = item.get("monitored").and_then(Value::as_bool);
                let unaired = if monitored == Some(false) {
                    HashSet::new()
                } else {
                    unaired_seasons(&show, crate::clock::now_millis())
                };
                let (seasons, of_server) = self
                    .run
                    .series_seasons(server, item, tvdb, (tmdb_id, show), self.slot())
                    .await?;
                let (seasons, listed) = self.renumbered(tmdb_id, seasons, &of_server).await?;
                let opts = ArrRun::show_opts(server, item, false);
                let media = new_show(tmdb_id, Some(tvdb), &seasons, &opts, false);
                (
                    Some(media),
                    tmdb_id,
                    Some(tvdb),
                    listed,
                    unaired,
                    monitored == Some(true) && of_server.is_empty(),
                )
            }
        };
        let (_, external_service_id, external_service_slug) = ArrRun::service_opts(server, item);
        Ok(Copy {
            tmdb_id,
            tvdb_id: tvdb,
            row: ServiceStatusRow {
                service_id: self.id,
                status: media.as_ref().map_or(UNKNOWN, |m| m.status),
                external_service_id,
                external_service_slug,
                season_statuses: media
                    .map(|m| m.seasons)
                    .unwrap_or_default()
                    .iter()
                    .map(|s| (s.season_number, s.status))
                    .collect(),
            },
            listed,
            awaiting_listing,
            unaired,
        })
    }

    /// TMDB's `seasons` of a show as the server has them, and which of them
    /// it lists, given the seasons `of_server` in its own numbers.
    ///
    /// A request is sent in the server's numbers, which the mapping datasets
    /// translate TMDB's to. Read without that, a season asked for as another
    /// one looks as if it had never been taken.
    async fn renumbered(
        &self,
        tmdb_id: i64,
        mut seasons: Vec<ProcessableSeason>,
        of_server: &[ProcessableSeason],
    ) -> Result<(Vec<ProcessableSeason>, HashSet<i64>)> {
        let db = &self.run.scan.job.state.db;
        let mut listed: HashSet<i64> = of_server.iter().map(|s| s.season_number).collect();
        for season in &mut seasons {
            let number = season.season_number;
            let numbers = crate::mapping::sonarr_seasons(db, tmdb_id, &[number]).await?;
            if numbers == [number] {
                continue;
            }
            if let Some(merged) = merged_season(number, &numbers, of_server) {
                listed.insert(number);
                *season = merged;
            } else {
                // The server's season of that number is another one.
                listed.remove(&number);
                season.episodes = 0;
                season.processing = false;
            }
        }
        Ok((seasons, listed))
    }

    /// Bring a listed title's row and its requests up to date.
    async fn title(&self, item: &Value) -> Result<()> {
        let mut copy = self.read_copy(item).await?;
        let _title = self.run.scan.lock_title(copy.tmdb_id).await;
        if !self.still_labelled().await? {
            return Ok(());
        }
        let db = &self.run.scan.job.state.db;
        let Some(media) = find_media(db, copy.tmdb_id, self.run.arr.media_type()).await? else {
            if copy.row.status == UNKNOWN {
                return Ok(());
            }
            let _server = serviceslot::write_guard(self.run.arr.media_type(), self.id).await;
            if !self.still_labelled().await? {
                return Ok(());
            }
            // Known only here: the default and 4K copies stay unknown.
            let row = MediaRow {
                media_type: self.run.arr.media_type().to_owned(),
                tmdb_id: copy.tmdb_id,
                tvdb_id: copy.tvdb_id,
                status: UNKNOWN,
                status4k: UNKNOWN,
                ..MediaRow::default()
            };
            let media_id = insert_media(db, &row).await?;
            return serviceslot::upsert(&mut Exec::Db(db), media_id, &copy.row).await;
        };
        let stored = media.service(self.id);
        let approved = self.approved_for(media.id).await?;
        // The list may predate what an approval or a removal just did.
        let doubtful = given_up(stored, &copy, &approved).is_some()
            || (stored.is_some_and(|row| row.status == DELETED) && copy.row.status != UNKNOWN);
        if doubtful {
            let id = copy.tvdb_id.unwrap_or(copy.tmdb_id);
            let Some(Some(now)) = self.ask(id).await else {
                return Ok(());
            };
            copy = self.read_copy(&now).await?;
        }
        let _server = serviceslot::write_guard(self.run.arr.media_type(), self.id).await;
        if !self.still_labelled().await? {
            return Ok(());
        }
        // A removal, approval or another scan may have changed the row
        // while the confirmation lookup was running.
        let fresh = db.media_by_ids(&[media.id], false).await?.pop();
        if fresh.as_ref().and_then(|m| m.service(self.id)) != stored {
            return Ok(());
        }
        // Approval need not change a copy already marked PROCESSING.
        let approved = self.approved_for(media.id).await?;
        let (known, newer): (Vec<_>, Vec<_>) = approved.into_iter().partition(|r| self.knew(r));
        let mut gone = given_up(stored, &copy, &known);
        if gone.is_some() && !newer.is_empty() {
            if self.run.arr == Arr::Radarr {
                gone = None;
            } else if let Some(seasons) = &mut gone {
                let wanted = awaited_seasons(stored, &newer);
                seasons.retain(|n| !wanted.contains(n));
            }
        }
        if self.run.arr == Arr::Radarr {
            if copy.row.status == UNKNOWN && !newer.is_empty() {
                copy.row.status = PROCESSING;
            }
        } else {
            let all: Vec<RequestRow> = known.iter().chain(&newer).cloned().collect();
            keep_waiting(&mut copy, stored, &all, gone.as_ref());
        }
        // The requests first: with the row reset but a request still
        // approved, no later scan would find it.
        if let Some(gone) = gone.filter(|g| self.run.arr == Arr::Radarr || !g.is_empty()) {
            let plan = plan_closing(&known, &gone, copy.row.status == UNKNOWN);
            self.run.scan.trim_requests(media.tmdb_id, &plan).await?;
            self.decline(
                &media,
                &plan.decline,
                &format!("after {} stopped pursuing it", self.name()),
            )
            .await?;
        }
        if stored != Some(&copy.row) && !(stored.is_none() && copy.row.status == UNKNOWN) {
            let _guard = crate::routes::requestcreate::REQUEST_LOCK.lock().await;
            // Closing abandoned requests runs hooks outside the request lock.
            // Leave the row alone if more work arrived in that interval.
            let current = self.approved_for(media.id).await?;
            if added_work(&current, &known, &newer) {
                return Ok(());
            }
            serviceslot::upsert(&mut Exec::Db(db), media.id, &copy.row).await?;
            self.run.scan.debug(&format!(
                "Updated {} on {}",
                js_string(item.get("title")),
                self.name()
            ));
        }
        if self.open.contains(&media.id) {
            settle_service(&lc_of(self.run.scan), &media, &copy.row).await?;
        }
        Ok(())
    }

    /// Decline those of these requests that are still approved.
    async fn decline(&self, media: &MediaRow, requests: &[i64], reason: &str) -> Result<()> {
        for id in requests {
            let approved = self.approved_for(media.id).await?;
            if approved.iter().any(|r| r.id == *id) {
                self.run
                    .scan
                    .decline_requests(media, &[*id], reason)
                    .await?;
            }
        }
        Ok(())
    }

    /// After a complete list: the titles with a row or an approved request
    /// for this copy that the server didn't list.
    async fn cleanup(&self) -> Result<()> {
        let db = &self.run.scan.job.state.db;
        let rows = db
            .rows(
                &format!(
                    r#"SELECT CAST(s."mediaId" AS BIGINT) AS "id" FROM "media_service_status" s INNER JOIN "media" m ON m."id" = s."mediaId" WHERE m."mediaType" = ?1 AND s."serviceId" = ?2 AND s."status" NOT IN ({UNKNOWN}, {DELETED})"#
                ),
                &[
                    Bind::Text(self.run.arr.media_type().to_owned()),
                    Bind::Int(self.id),
                ],
            )
            .await?;
        let ids: BTreeSet<i64> = rows
            .iter()
            .filter_map(|r| r.get("id").and_then(Value::as_i64))
            .chain(self.approved.iter().map(|(_, media)| *media))
            .collect();
        for id in ids {
            self.run.scan.check()?;
            if self.silent.load(Ordering::Relaxed) {
                break;
            }
            let Some(media) = db.media_by_ids(&[id], false).await?.pop() else {
                continue;
            };
            if let Err(e) = self.orphan(&media).await {
                self.run.scan.error(
                    &format!("Cleaning up {} on {} failed", media.tmdb_id, self.name()),
                    &e,
                );
            }
        }
        Ok(())
    }

    /// Reset a title's row and close its requests once the server confirms
    /// it doesn't have it: one that got a season is done with that, the
    /// others are declined.
    async fn orphan(&self, media: &MediaRow) -> Result<()> {
        let id = match self.run.arr {
            Arr::Radarr => Some(media.tmdb_id),
            Arr::Sonarr => media.tvdb_id.filter(|t| *t != 0),
        };
        let listed = {
            let seen = lock(&self.seen);
            seen.tmdb.contains(&media.tmdb_id)
                || media.tvdb_id.is_some_and(|t| seen.tvdb.contains(&t))
        };
        // Without an id to ask for, its absence can't be confirmed.
        let Some(id) = id.filter(|_| !listed) else {
            return Ok(());
        };
        let _title = self.run.scan.lock_title(media.tmdb_id).await;
        if !matches!(self.ask(id).await, Some(None)) {
            return Ok(());
        }
        let _server = serviceslot::write_guard(self.run.arr.media_type(), self.id).await;
        if !self.still_labelled().await? {
            return Ok(());
        }
        let approved = self.approved_for(media.id).await?;
        // Approved during the scan: it may be on its way there right now.
        if !approved.iter().all(|r| self.knew(r)) {
            return Ok(());
        }
        let plan = plan_closing(&approved, &BTreeSet::new(), true);
        self.run.scan.trim_requests(media.tmdb_id, &plan).await?;
        self.decline(
            media,
            &plan.decline,
            &format!("not found on {}", self.name()),
        )
        .await?;
        let db = &self.run.scan.job.state.db;
        {
            let _guard = crate::routes::requestcreate::REQUEST_LOCK.lock().await;
            if added_work(&self.approved_for(media.id).await?, &approved, &[]) {
                return Ok(());
            }
            serviceslot::mark_gone(&mut Exec::Db(db), media.id, self.id).await?;
        }
        // Those left with what came in and what had failed.
        let gone = ServiceStatusRow {
            service_id: self.id,
            status: DELETED,
            ..ServiceStatusRow::default()
        };
        settle_service(&lc_of(self.run.scan), media, &gone).await?;
        self.run.scan.info(&format!(
            "{} {} is no longer on {}.",
            if self.run.arr == Arr::Sonarr {
                "Show"
            } else {
                "Movie"
            },
            media.tmdb_id,
            self.name()
        ));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
