//! `PUT /request/{id}` (movies and whole seasons, for all the pending
//! requests of a press; episode selections in `super::requestepisodes`) and `DELETE /request/{id}` with the
//! subscriber's `afterRemove`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::http::Method;
use serde_json::{Map, Value};

use super::draft::{body_object, downloads_for, forward_on_err, opt_text, user_json};
use super::requestcreate::{
    has_all, names_labelled, press_units, Quota, LABELLED_SERVER, SEASONS_ONLY,
};
use super::{Outcome, Ready, Table};
use crate::auth::CurrentUser;
use crate::db::{Bind, Db, RequestRow, SeasonRequestRow};
use crate::dbtx::Exec;
use crate::jobs::syncutil::Tx;
use crate::lifecycle::{Entity, Lc, UserRel, COMPLETED, DECLINED, PENDING};
use crate::serviceslot::section;

type Native<'a> = Pin<Box<dyn Future<Output = Outcome> + Send + 'a>>;

/// `Permission` bits.
const MANAGE_USERS: i64 = 8;
const MANAGE_REQUESTS: i64 = 16;
const REQUEST_ADVANCED: i64 = 8192;

/// `MediaStatus.UNKNOWN` and `DELETED`.
const M_UNKNOWN: i64 = 1;
const M_DELETED: i64 = 7;

/// This module's routes.
pub(super) const ROUTES: &Table = &[
    ("/api/v1/request/{id}", Method::PUT, edit),
    ("/api/v1/request/{id}", Method::DELETE, remove),
];

pub(super) fn lc(ctx: &Ready<'_>) -> Lc {
    Lc {
        state: Arc::clone(&ctx.shared),
        settings: Arc::clone(&ctx.settings),
    }
}

/// The edit body as the spec lets it through; other keys are ignored.
pub(super) struct Body {
    media_type: String,
    pub(super) seasons: Option<Vec<i64>>,
    pub(super) server_id: Option<i64>,
    pub(super) profile_id: Option<i64>,
    pub(super) root_folder: Option<String>,
    pub(super) language_profile_id: Option<i64>,
    /// `metadataLanguageId`: absent keeps the stored one, `null` clears it.
    pub(super) metadata_language_id: super::params::Assign,
    user_id: Option<i64>,
    pub(super) tags: Option<Vec<i64>>,
    /// `episodeSelection`, when sent.
    pub(super) episode_selection: Option<Value>,
    /// Whether the handler assigns the routing fields (server, profiles,
    /// root folder, tags) from the body; off for a series edit by someone
    /// who may not make advanced requests.
    pub(super) routing: bool,
}

impl Body {
    /// Leave the request's routing as it is: the requester may not pick it.
    fn keep_routing(&mut self) {
        self.server_id = None;
        self.profile_id = None;
        self.root_folder = None;
        self.language_profile_id = None;
        self.metadata_language_id = super::params::Assign::Keep;
        self.tags = None;
        self.routing = false;
    }
}

fn int_list(value: &Value, what: &str) -> Result<Vec<i64>, String> {
    value
        .as_array()
        .ok_or_else(|| format!("{what} isn't a list"))?
        .iter()
        .map(|v| {
            v.as_i64()
                .ok_or_else(|| format!("{what} has a non-integer"))
        })
        .collect()
}

fn parse_body(ctx: &Ready<'_>) -> Result<Body, super::Fallback> {
    use super::params::body_int;
    let body = body_object(ctx)?;
    let media_type = match body.get("mediaType").and_then(Value::as_str) {
        Some(t @ ("movie" | "tv")) => t.to_owned(),
        _ => return Err(String::from("mediaType is the validator's").into()),
    };
    if body.get("is4k").is_some_and(|v| !v.is_boolean()) {
        return Err(String::from("is4k isn't a boolean").into());
    }
    let seasons = body
        .get("seasons")
        .map(|v| int_list(v, "seasons"))
        .transpose()?;
    if seasons.as_ref().is_some_and(|s| s.iter().any(|n| *n < 0)) {
        return Err(String::from("a negative season; the validator answers").into());
    }
    let user_id = match body.get("userId") {
        None | Some(Value::Null) => None,
        Some(_) => body_int(body, "userId")?,
    };
    Ok(Body {
        media_type,
        seasons,
        server_id: body_int(body, "serverId")?,
        profile_id: body_int(body, "profileId")?,
        root_folder: opt_text(body, "rootFolder")?,
        language_profile_id: body_int(body, "languageProfileId")?,
        metadata_language_id: super::params::body_id_assign(body, "metadataLanguageId")?,
        user_id: user_id.filter(|id| *id != 0),
        tags: body.get("tags").map(|v| int_list(v, "tags")).transpose()?,
        episode_selection: body.get("episodeSelection").cloned(),
        routing: true,
    })
}

/// The `tags` column transformer's `to`.
fn tags_column(tags: &[i64]) -> String {
    let joined = tags
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    if joined.is_empty() {
        String::from("none")
    } else {
        joined
    }
}

/// The columns a save writes: those assigned a defined value that differs
/// from the row, plus `modifiedById` when it is null (`TypeORM` always
/// counts a null relation as changed).
pub(super) fn changed_columns(
    e: &Entity,
    body: &Body,
    tv: bool,
    requested_by: i64,
) -> Vec<(&'static str, Bind)> {
    let row = &e.row;
    let mut sets = Vec::new();
    if let Some(v) = body.server_id.filter(|v| row.server_id != Some(*v)) {
        sets.push(("serverId", Bind::Int(v)));
    }
    if let Some(v) = body.profile_id.filter(|v| row.profile_id != Some(*v)) {
        sets.push(("profileId", Bind::Int(v)));
    }
    if let Some(v) = body
        .root_folder
        .as_ref()
        .filter(|v| row.root_folder.as_ref() != Some(*v))
    {
        sets.push(("rootFolder", Bind::Text(v.clone())));
    }
    if tv {
        if let Some(v) = body
            .language_profile_id
            .filter(|v| row.language_profile_id != Some(*v))
        {
            sets.push(("languageProfileId", Bind::Int(v)));
        }
        if body.metadata_language_id.changes(row.metadata_language_id) {
            sets.push((
                "metadataLanguageId",
                Bind::OptInt(body.metadata_language_id.value()),
            ));
        }
    }
    if let Some(tags) = &body.tags {
        let stored = tags_column(tags);
        if row.tags.as_ref() != Some(&stored) {
            sets.push(("tags", Bind::Text(stored)));
        }
    }
    if row.requested_by_id != Some(requested_by) {
        sets.push(("requestedById", Bind::Int(requested_by)));
    }
    if row.modified_by_id.is_none() {
        sets.push(("modifiedById", Bind::OptInt(None)));
    }
    sets
}

/// The seasons of a series edit: kept, added and orphaned.
struct SeasonEdit {
    keep: Vec<SeasonRequestRow>,
    add: Vec<i64>,
    orphaned: Vec<i64>,
    units: i64,
}

impl SeasonEdit {
    const fn changes(&self) -> bool {
        !self.add.is_empty() || !self.orphaned.is_empty()
    }
}

/// Another request of the press that is edited along.
struct Sibling {
    row: RequestRow,
    /// Its seasons after the edit; `None` for a movie.
    seasons: Option<SeasonEdit>,
}

/// What an edit of the seasons does to the requests of a press.
struct PressEdit {
    named: SeasonEdit,
    siblings: Vec<Sibling>,
    /// Those with nothing left to ask for.
    emptied: Vec<RequestRow>,
}

/// `PUT /request/{id}`'s series branch up to the save, or the answer. The
/// `siblings` get the same seasons, each those its own copy lacks.
async fn season_edit(
    ctx: &Ready<'_>,
    e: &Entity,
    siblings: Vec<RequestRow>,
    requested: &[i64],
) -> Result<Result<PressEdit, Outcome>, String> {
    let tmdb_id = e.media.as_ref().map_or(0, |m| m.tmdb_id);
    let db = &ctx.state.db;
    let Some(media) = db
        .media_by_tmdb(tmdb_id, "tv")
        .await
        .map_err(|err| format!("database: {err:#}"))?
    else {
        return Err(String::from("the request could not be loaded"));
    };
    let others = db
        .requests_of_media(media.id)
        .await
        .map_err(|err| format!("database: {err:#}"))?;
    let plan = |row: &RequestRow| {
        let slot = row.slot();
        let existing: Vec<i64> = others
            .iter()
            .filter(|r| {
                r.slot() == slot && r.id != row.id && r.status != DECLINED && r.status != COMPLETED
            })
            .flat_map(season_numbers)
            .collect();
        // Seasons the library already has (in this slot) can't be added.
        let covered: Vec<i64> = media
            .seasons_in(slot)
            .into_iter()
            .filter(|(_, status)| *status != M_UNKNOWN && *status != M_DELETED)
            .map(|(number, _)| number)
            .collect();
        plan_season_edit(requested, &existing, &row.seasons, &covered)
    };
    let Some(named) = plan(&e.row) else {
        return Ok(Err(ctx.error(202, "No seasons available to request")));
    };
    let mut edit = PressEdit {
        named,
        siblings: Vec::new(),
        emptied: Vec::new(),
    };
    for row in siblings {
        match plan(&row) {
            Some(seasons) => edit.siblings.push(Sibling {
                row,
                seasons: Some(seasons),
            }),
            None => edit.emptied.push(row),
        }
    }
    Ok(Ok(edit))
}

fn season_numbers(row: &RequestRow) -> Vec<i64> {
    row.seasons.iter().map(|s| s.season_number).collect()
}

/// The seasons a series edit ends up with: those requested that no other
/// request holds, minus seasons the library covers unless this request
/// holds them already. `None` when nothing is left.
fn plan_season_edit(
    requested: &[i64],
    elsewhere: &[i64],
    current: &[SeasonRequestRow],
    covered: &[i64],
) -> Option<SeasonEdit> {
    let held: Vec<i64> = current.iter().map(|s| s.season_number).collect();
    let filtered: Vec<i64> = requested
        .iter()
        .copied()
        .filter(|s| !elsewhere.contains(s))
        .collect();
    let kept = filtered.iter().filter(|s| held.contains(s)).count();
    let add: Vec<i64> = filtered
        .iter()
        .copied()
        .filter(|s| !held.contains(s) && !covered.contains(s))
        .collect();
    let units = kept + add.len();
    if units == 0 {
        return None;
    }
    let (keep, orphaned): (Vec<SeasonRequestRow>, Vec<SeasonRequestRow>) = current
        .iter()
        .cloned()
        .partition(|s| filtered.contains(&s.season_number));
    Some(SeasonEdit {
        keep,
        add,
        orphaned: orphaned.iter().map(|s| s.id).collect(),
        units: i64::try_from(units).unwrap_or(i64::MAX),
    })
}

/// Refuse an edit that would move the request to another copy: a service
/// request stays with its labelled server and no other request may go to
/// one. A labelled server takes no episodes, and neither do the requests
/// made together with one of its own: an edit is for all of them.
fn check_copy(ctx: &Ready<'_>, e: &Entity, body: &Body) -> Result<(), &'static str> {
    let row = &e.row;
    if row.is_service_request {
        if body.server_id.is_some() && body.server_id != row.server_id {
            return Err("This request cannot move to another server.");
        }
    } else if names_labelled(&ctx.settings, section(&body.media_type), body.server_id) {
        return Err(LABELLED_SERVER);
    }
    if body.episode_selection.is_some() && (row.is_service_request || row.request_group.is_some()) {
        return Err(SEASONS_ONLY);
    }
    Ok(())
}

/// The other requests of the same press: those an edit changes too, as they
/// still wait and have the same requester, and the rest.
async fn press_of(
    ctx: &Ready<'_>,
    e: &Entity,
) -> Result<(Vec<RequestRow>, Vec<RequestRow>), String> {
    let groups = e.row.request_group.as_slice();
    let mut rows = ctx
        .state
        .db
        .requests_in_groups(groups)
        .await
        .map_err(|err| format!("database: {err:#}"))?;
    rows.retain(|r| r.id != e.row.id);
    Ok(rows
        .into_iter()
        .partition(|r| r.status == PENDING && r.requested_by_id == e.row.requested_by_id))
}

/// Whether the user's quota counts this request.
fn charged(row: &RequestRow, user: i64) -> bool {
    row.requested_by_id == Some(user) && row.status != DECLINED && !row.ignore_quota
}

/// What a press uses of the quota, by the units and seasons of each request
/// the quota counts; as `Db::tv_quota_used` adds it up.
fn units_of(requests: &[(i64, Vec<i64>)]) -> i64 {
    match requests {
        [(units, _)] => *units,
        _ => press_units(
            requests
                .iter()
                .map(|(units, list)| (*units, list.as_slice())),
        ),
    }
}

/// Whether a series edit goes past the new requester's quota, which counts
/// each season of a press once: judged by all its requests after the edit,
/// the `rest` being those that stay as they are.
fn edit_exceeds(
    quota: &Quota,
    row: &RequestRow,
    edit: &PressEdit,
    rest: &[RequestRow],
    request_user: i64,
) -> bool {
    let owner_changing = row.requested_by_id != Some(request_user);
    let mut before: Vec<(i64, Vec<i64>)> = rest
        .iter()
        .filter(|r| charged(r, request_user))
        .map(|r| (r.tv_quota_units, season_numbers(r)))
        .collect();
    let mut after = before.clone();
    let edited = edit
        .siblings
        .iter()
        .map(|s| (&s.row, s.seasons.as_ref()))
        .chain([(row, Some(&edit.named))])
        .chain(edit.emptied.iter().map(|row| (row, None)))
        .filter(|(row, _)| !row.ignore_quota);
    for (row, seasons) in edited {
        if !owner_changing {
            before.push((row.tv_quota_units, season_numbers(row)));
        }
        if let Some(edit) = seasons {
            let kept = edit.keep.iter().map(|s| s.season_number);
            let numbers = kept.chain(edit.add.iter().copied()).collect();
            after.push((edit.units, numbers));
        }
    }
    let held = quota.held_units(false, row.created_at.as_deref(), units_of(&before));
    quota.edit_exceeds(row.ignore_quota, units_of(&after), held)
}

/// A pending request the caller may edit.
struct Editable {
    e: Entity,
    /// The requester after the edit.
    request_user: UserRel,
    tv: bool,
    /// A series request for episodes, or becoming one.
    episodic: bool,
    /// Whether the request moves to another user.
    owner_changing: bool,
}

/// The request as stored, once the caller's rights to this edit are
/// settled; routing they may not pick is taken out of `body`.
async fn editable(
    ctx: &Ready<'_>,
    user: &CurrentUser,
    id: i64,
    body: &mut Body,
) -> Result<Editable, Outcome> {
    let e = match lc(ctx).load(id).await {
        Ok(Some(e)) => e,
        Ok(None) => return Err(ctx.error(404, "Request not found.")),
        Err(err) => {
            return Err(Outcome::forward(format!(
                "loading request {id} failed: {err:#}"
            )))
        }
    };
    let Some(media_type) = e.media.as_ref().map(|m| m.media_type.clone()) else {
        return Err(Outcome::forward("the request has no media"));
    };
    if body.media_type != media_type {
        return Err(ctx.error(400, "A request cannot change its media type."));
    }
    let Some(owner) = e.row.requested_by_id else {
        return Err(Outcome::forward("the request has no requester"));
    };
    let tv = media_type == "tv";
    if (owner != user.id || (!tv && !user.has_permission(REQUEST_ADVANCED)))
        && !user.has_permission(MANAGE_REQUESTS)
    {
        return Err(ctx.error(403, "You do not have permission to modify this request."));
    }
    if e.row.status != PENDING {
        return Err(ctx.error(409, "Only pending requests can be modified."));
    }
    // A movie edit is only open to advanced requesters (above); a series
    // owner without the permission may change the seasons, not where
    // the request goes.
    if tv && !user.has_permission(MANAGE_REQUESTS | REQUEST_ADVANCED) {
        body.keep_routing();
    }
    check_copy(ctx, &e, body).map_err(|why| ctx.error(400, why))?;
    if e.row.is_service_request && body.routing {
        // Its server isn't up for a change, so leaving it out isn't one.
        body.server_id = e.row.server_id;
    }
    let mut request_user: Option<UserRel> = e.requested_by.clone();
    if let Some(uid) = body.user_id {
        if uid != owner && !has_all(user.permissions, MANAGE_USERS | MANAGE_REQUESTS) {
            return Err(ctx.error(
                403,
                "You do not have permission to modify the request user.",
            ));
        }
        match ctx.state.db.user_record(uid).await {
            Ok(Some(rel)) => request_user = Some(rel),
            // `findOneOrFail` throws into the handler's catch.
            Ok(None) => return Err(ctx.error(500, "User not found.")),
            Err(e) => return Err(ctx.error(500, &crate::db::failure_message(&e))),
        }
    }
    let Some(request_user) = request_user else {
        return Err(Outcome::forward("the requester is gone"));
    };
    let episodic = tv
        && (e
            .row
            .episode_selection_type
            .as_ref()
            .is_some_and(|t| !t.is_empty())
            || body
                .episode_selection
                .as_ref()
                .is_some_and(|s| !s.is_null()));
    Ok(Editable {
        // A new owner's quota is charged for the whole request.
        owner_changing: request_user.0.id != owner,
        e,
        request_user,
        tv,
        episodic,
    })
}

/// `PUT /request/{id}`.
fn edit<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        forward_on_err!(ctx.no_query());
        let user = forward_on_err!(ctx.authenticated(0));
        let id = forward_on_err!(super::params::path_int(ctx, 0));
        let mut body = forward_on_err!(parse_body(ctx));
        let before = match editable(ctx, user, id, &mut body).await {
            Ok(before) => before,
            Err(answer) => return answer,
        };
        // An episode selection asks TMDB, TVDB and Jellyfin, so before the
        // lock.
        let resolved = if before.episodic {
            match super::requestepisodes::resolved(ctx, &before.e, &body, &before.request_user)
                .await
            {
                Ok(resolved) => Some(resolved),
                Err(answer) => return answer,
            }
        } else {
            None
        };
        // Serialized with request creation, so an edit and a new request
        // can't both claim the same season or the same quota. The request
        // is read again: it may have changed since.
        let _guard = super::requestcreate::REQUEST_LOCK.lock().await;
        let Editable {
            mut e,
            request_user,
            tv,
            episodic,
            owner_changing,
        } = match editable(ctx, user, id, &mut body).await {
            Ok(now) => now,
            Err(answer) => return answer,
        };
        if episodic {
            // Seasons only, for a request that took episodes meanwhile.
            let Some(resolved) = resolved else {
                return super::requestepisodes::selection_needed(ctx);
            };
            // A watch-ahead starts where its requester is in the show.
            if resolved.kind == "watchAhead" && before.request_user.0.id != request_user.0.id {
                return ctx.error(
                    409,
                    "The request was given to another user meanwhile. Try again.",
                );
            }
            return super::requestepisodes::edit(ctx, &e, &body, &request_user, resolved).await;
        }
        let (siblings, rest) = forward_on_err!(press_of(ctx, &e).await);
        let mut emptied = Vec::new();
        let (seasons, siblings) = if tv {
            let Some(requested) = body.seasons.clone().filter(|s| !s.is_empty()) else {
                return ctx.error(
                    400,
                    "Missing seasons. If you want to cancel a series request, use the DELETE method.",
                );
            };
            let edit = match forward_on_err!(season_edit(ctx, &e, siblings, &requested).await) {
                Ok(edit) => edit,
                Err(answer) => return answer,
            };
            let (_, tv_quota) =
                forward_on_err!(super::requestcreate::quotas(ctx, &request_user).await);
            if edit_exceeds(&tv_quota, &e.row, &edit, &rest, request_user.0.id) {
                return ctx.error(403, "Series Quota exceeded.");
            }
            emptied = edit.emptied;
            (Some(edit.named), edit.siblings)
        } else {
            // Moving a movie request onto another user charges their quota,
            // once for all the requests of a press.
            if owner_changing
                && !e.row.ignore_quota
                && !rest.iter().any(|r| charged(r, request_user.0.id))
            {
                let (movie_quota, _) =
                    forward_on_err!(super::requestcreate::quotas(ctx, &request_user).await);
                if movie_quota.restricted {
                    return ctx.error(403, "Movie Quota exceeded.");
                }
            }
            let siblings = siblings
                .into_iter()
                .map(|row| Sibling { row, seasons: None });
            (None, siblings.collect())
        };
        let mut sets = changed_columns(&e, &body, tv, request_user.0.id);
        sets.extend(units_column(&e.row, seasons.as_ref()));
        let along =
            forward_on_err!(
                Along::new(&ctx.state.db, siblings, emptied, request_user.0.id)
                    .await
                    .map_err(|err| format!("database: {err:#}"))
            );
        let seasons_change = seasons.as_ref().is_some_and(SeasonEdit::changes);
        let loaded_json = forward_on_err!(loaded_json(ctx, &e, &request_user).await);
        let unchanged = sets.is_empty() && !seasons_change && along.is_empty();
        if unchanged {
            return ctx.json(&edited_json(loaded_json, &e, &body, tv, seasons.as_ref()));
        }
        if let Err(err) = save(&ctx.state.db, &mut e, &sets, seasons.as_ref(), &along).await {
            tracing::error!("editing request {id} failed: {err:#}");
            return ctx.error(500, &format!("{err:#}"));
        }
        ctx.json(&edited_json(loaded_json, &e, &body, tv, seasons.as_ref()))
    })
}

/// The request as `findOne` loads it, with the new requester.
pub(super) async fn loaded_json(
    ctx: &Ready<'_>,
    e: &Entity,
    requested_by: &UserRel,
) -> Result<Map<String, Value>, String> {
    let media: Vec<&crate::db::MediaRow> = e.media.iter().collect();
    let downloads = downloads_for(&media);
    let mut out = Map::new();
    super::request::columns(&mut out, &e.row);
    out.insert(
        String::from("media"),
        e.media.as_ref().map_or(Value::Null, |m| {
            crate::media::media_json(m, &ctx.settings, &downloads, true)
        }),
    );
    out.insert(String::from("requestedBy"), user_json(requested_by)?);
    out.insert(
        String::from("modifiedBy"),
        e.modified_by.as_ref().map_or(Ok(Value::Null), user_json)?,
    );
    out.insert(
        String::from("seasons"),
        super::request::seasons_json(&e.row.seasons),
    );
    out.insert(
        String::from("episodes"),
        super::request::episodes_json(&e.row.episodes),
    );
    out.insert(
        String::from("seasonCount"),
        super::request::count_of(&e.row.seasons),
    );
    Ok(out)
}

/// The column a series edit changes besides those of [`changed_columns`].
fn units_column(row: &RequestRow, seasons: Option<&SeasonEdit>) -> Option<(&'static str, Bind)> {
    seasons
        .filter(|edit| edit.units != row.tv_quota_units)
        .map(|edit| ("tvQuotaUnits", Bind::Int(edit.units)))
}

/// What an edit writes to the other requests of the press.
#[derive(Default)]
struct Along {
    edits: Vec<SiblingWrite>,
    /// The statements that delete the requests with nothing left.
    removals: Vec<(String, Vec<Bind>)>,
}

/// The changes of one of them, by its id.
struct SiblingWrite {
    id: i64,
    sets: Vec<(&'static str, Bind)>,
    seasons: Option<SeasonEdit>,
}

impl Along {
    /// The seasons and the requester are the press's; where a request goes
    /// is its own.
    async fn new(
        db: &Db,
        siblings: Vec<Sibling>,
        emptied: Vec<RequestRow>,
        requested_by: i64,
    ) -> anyhow::Result<Self> {
        let mut along = Self::default();
        for Sibling { row, seasons } in siblings {
            let mut sets = Vec::new();
            if row.requested_by_id != Some(requested_by) {
                sets.push(("requestedById", Bind::Int(requested_by)));
            }
            sets.extend(units_column(&row, seasons.as_ref()));
            if !sets.is_empty() || seasons.as_ref().is_some_and(SeasonEdit::changes) {
                along.edits.push(SiblingWrite {
                    id: row.id,
                    sets,
                    seasons,
                });
            }
        }
        for row in emptied {
            let gone = Entity {
                row,
                media: None,
                requested_by: None,
                modified_by: None,
                replaced: 0,
            };
            along.removals.extend(removal(db, &gone).await?);
        }
        Ok(along)
    }

    const fn is_empty(&self) -> bool {
        self.edits.is_empty() && self.removals.is_empty()
    }
}

/// The writes of the save: new seasons, the row, orphaned seasons, in
/// one transaction as the cascaded `requestRepository.save` runs them, and
/// in it what changes `along`.
async fn save(
    db: &Db,
    e: &mut Entity,
    sets: &[(&'static str, Bind)],
    seasons: Option<&SeasonEdit>,
    along: &Along,
) -> anyhow::Result<()> {
    let mut tx = Tx::begin(db).await?;
    let exec = &mut Exec::Tx(&mut tx);
    let added = save_rows(exec, e.row.id, sets, seasons).await?;
    for edit in &along.edits {
        save_rows(exec, edit.id, &edit.sets, edit.seasons.as_ref()).await?;
    }
    for (sql, binds) in &along.removals {
        exec.execute(sql, binds).await?;
    }
    tx.commit().await?;
    if let Some(fresh) = db.request_by_id(e.row.id).await? {
        if !sets.is_empty() {
            e.row.updated_at = fresh.updated_at;
        }
        e.row.seasons = fresh
            .seasons
            .into_iter()
            .filter(|s| added.contains(&s.id))
            .collect();
    }
    Ok(())
}

/// The statements of [`save`]; the ids of the added seasons.
async fn save_rows(
    exec: &mut Exec<'_>,
    request_id: i64,
    sets: &[(&'static str, Bind)],
    seasons: Option<&SeasonEdit>,
) -> anyhow::Result<Vec<i64>> {
    let mut added = Vec::new();
    if let Some(edit) = seasons {
        for number in &edit.add {
            let sid = exec
                .scalar(
                    &format!(
                        r#"INSERT INTO "season_request" ("seasonNumber", "status", "createdAt", "updatedAt", "requestId") VALUES (?1, ?2, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?3){}"#,
                        super::draft::RETURNING_ID
                    ),
                    &[Bind::Int(*number), Bind::Int(PENDING), Bind::Int(request_id)],
                )
                .await?;
            added.push(sid);
        }
    }
    if !sets.is_empty() {
        let mut binds: Vec<Bind> = sets.iter().map(|(_, b)| b.clone()).collect();
        let assignments: Vec<String> = sets
            .iter()
            .enumerate()
            .map(|(i, (column, _))| format!(r#""{column}" = ?{}"#, i + 1))
            .collect();
        binds.push(Bind::Int(request_id));
        exec.execute(
            &format!(
                r#"UPDATE "media_request" SET {}, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?{}"#,
                assignments.join(", "),
                binds.len()
            ),
            &binds,
        )
        .await?;
    }
    if let Some(edit) = seasons {
        for sid in &edit.orphaned {
            exec.execute(
                r#"UPDATE "season_request" SET "requestId" = NULL, "updatedAt" = CURRENT_TIMESTAMP WHERE "id" = ?1"#,
                &[Bind::Int(*sid)],
            )
            .await?;
        }
    }
    Ok(added)
}

/// The loaded JSON after the handler's assignments and the save.
fn edited_json(
    mut out: Map<String, Value>,
    e: &Entity,
    body: &Body,
    tv: bool,
    seasons: Option<&SeasonEdit>,
) -> Value {
    let number = |n: Option<i64>| n.map_or(Value::Null, Value::from);
    if body.routing {
        out.insert(String::from("serverId"), number(body.server_id));
        out.insert(String::from("profileId"), number(body.profile_id));
        out.insert(
            String::from("rootFolder"),
            body.root_folder.as_deref().map_or(Value::Null, Value::from),
        );
        out.insert(
            String::from("tags"),
            body.tags.as_ref().map_or(Value::Null, |t| {
                Value::Array(t.iter().copied().map(Value::from).collect())
            }),
        );
    }
    out.insert(
        String::from("updatedAt"),
        e.row.updated_at.as_deref().map_or(Value::Null, Value::from),
    );
    if tv {
        if body.routing {
            out.insert(
                String::from("languageProfileId"),
                number(body.language_profile_id),
            );
        }
        if body.metadata_language_id != super::params::Assign::Keep {
            out.insert(
                String::from("metadataLanguageId"),
                number(body.metadata_language_id.value()),
            );
        }
        out.insert(String::from("ongoingEpisodeRequestKey"), Value::Null);
    }
    if let Some(edit) = seasons {
        out.insert(String::from("tvQuotaUnits"), Value::from(edit.units));
        let text = |v: &Option<String>| v.as_deref().map_or(Value::Null, Value::from);
        let mut list = match super::request::seasons_json(&edit.keep) {
            Value::Array(list) => list,
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Object(_) => Vec::new(),
        };
        for s in &e.row.seasons {
            let mut item = Map::new();
            item.insert(String::from("seasonNumber"), Value::from(s.season_number));
            item.insert(String::from("status"), Value::from(s.status));
            item.insert(String::from("id"), Value::from(s.id));
            item.insert(String::from("createdAt"), text(&s.created_at));
            item.insert(String::from("updatedAt"), text(&s.updated_at));
            list.push(Value::Object(item));
        }
        out.insert(String::from("seasons"), Value::Array(list));
    }
    Value::Object(out)
}

/// `DELETE /request/{id}`: the requester may withdraw a pending request;
/// request managers any. The media and its seasons fall back afterwards.
fn remove<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let query = super::params::query(ctx).unwrap_or_else(|| {
            crate::openapi::request::parse_query(ctx.req.uri.query().unwrap_or_default())
        });
        if query.keys().any(|key| key != "pendingGroup") {
            return ctx.error(400, "Unknown query parameter");
        }
        let withdraw = match query.get("pendingGroup") {
            None => false,
            Some(Value::Bool(flag)) => *flag,
            Some(Value::String(flag)) if flag == "true" => true,
            Some(Value::String(flag)) if flag == "false" => false,
            _ => return ctx.error(400, "pendingGroup must be a boolean"),
        };
        let user = forward_on_err!(ctx.authenticated(0));
        let id = forward_on_err!(super::params::path_int(ctx, 0));
        let lc = lc(ctx);
        // Serialize the release snapshot and transaction with approvals.
        let _guard = super::requestcreate::REQUEST_LOCK.lock().await;
        let e = match lc.load(id).await {
            Ok(Some(e)) => e,
            Ok(None) => return ctx.error(404, "Request not found."),
            Err(err) => return Outcome::forward(format!("loading request {id} failed: {err:#}")),
        };
        if withdraw {
            let manager = user.has_permission(MANAGE_REQUESTS);
            if !manager && e.row.requested_by_id != Some(user.id) {
                return ctx.error(403, "You cannot withdraw this request.");
            }
            if e.row.status != PENDING {
                return ctx.error(409, "Only pending requests can be withdrawn.");
            }
            let mut group = match super::requestwrite::others_pending(ctx, &lc, &e).await {
                Ok(rows) => rows,
                Err(err) => return Outcome::forward(format!("loading pending group: {err:#}")),
            };
            if !manager
                && group
                    .iter()
                    .any(|other| other.row.requested_by_id != Some(user.id))
            {
                return ctx.error(403, "You cannot withdraw this group.");
            }
            group.push(e);
            return match remove_group(&ctx.state.db, &group).await {
                Ok(()) => Ready::no_content(),
                Err(err) => {
                    tracing::error!("Withdrawing pending requests failed: {err:#}");
                    ctx.error(500, "Unable to withdraw requests.")
                }
            };
        }
        if !user.has_permission(MANAGE_REQUESTS) {
            match e.row.requested_by_id {
                Some(owner) if owner == user.id && e.row.status == PENDING => {}
                Some(_) => {
                    return ctx.error(401, "You do not have permission to delete this request.");
                }
                None => return ctx.error(404, "Request not found."),
            }
        }
        if e.media.is_none() {
            return ctx.error(404, "Request not found.");
        }
        // `remove` runs the subscriber's `afterRemove` in its transaction:
        // when the media can't be updated, the request stays.
        if let Err(err) = remove_with_hook(&ctx.state.db, &e).await {
            tracing::error!("Something went wrong deleting a request: {err:#}");
            return ctx.error(404, "Request not found.");
        }
        Ready::no_content()
    })
}

/// The statements that delete a request, `afterRemove`'s writes after it.
async fn removal(db: &Db, e: &Entity) -> anyhow::Result<Vec<(String, Vec<Bind>)>> {
    removal_for(db, e, &[e.row.id]).await
}

async fn removal_for(db: &Db, e: &Entity, ids: &[i64]) -> anyhow::Result<Vec<(String, Vec<Bind>)>> {
    let mut statements = vec![(
        String::from(r#"DELETE FROM "media_request" WHERE "id" = ?1"#),
        vec![Bind::Int(e.row.id)],
    )];
    statements.extend(crate::lifecycle::after_remove(db, e, ids).await?);
    Ok(statements)
}

/// Those of [`removal`], in one transaction.
async fn remove_with_hook(db: &Db, e: &Entity) -> anyhow::Result<()> {
    remove_group(db, std::slice::from_ref(e)).await
}

// Called under REQUEST_LOCK. Compute the status after all members have
// gone, then commit the deletes and their lifecycle writes together.
async fn remove_group(db: &Db, group: &[Entity]) -> anyhow::Result<()> {
    let ids: Vec<_> = group.iter().map(|e| e.row.id).collect();
    let mut statements = Vec::new();
    for e in group {
        statements.extend(removal_for(db, e, &ids).await?);
    }
    let mut tx = Tx::begin(db).await?;
    for (sql, binds) in &statements {
        tx.execute(sql, binds).await?;
    }
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;

    use anyhow::Context;
    use serde_json::json;

    use crate::dbtx::scratch::{self, ints, PENDING_SEASON_ONE};
    use crate::routes::testkit::Kit;

    #[test]
    fn an_edit_never_adds_seasons_the_library_covers() -> anyhow::Result<()> {
        let held = |n: i64| SeasonRequestRow {
            id: n * 10,
            season_number: n,
            ..SeasonRequestRow::default()
        };
        let current = [held(1), held(2)];
        // Season 2 is held and available: it stays. Season 3 is available
        // and not held: it isn't added. Season 4 is new.
        let edit =
            plan_season_edit(&[2, 3, 4], &[], &current, &[2, 3]).context("seasons are left")?;
        let kept: Vec<i64> = edit.keep.iter().map(|s| s.season_number).collect();
        assert_eq!(kept, [2], "the held season stays");
        assert_eq!(edit.add, [4], "only the uncovered season is added");
        assert_eq!(edit.orphaned, [10], "season 1 is let go");
        assert_eq!(edit.units, 2, "charged for what the request ends up with");
        assert!(
            plan_season_edit(&[3], &[], &current, &[3]).is_none(),
            "only covered seasons: nothing to request"
        );
        assert!(
            plan_season_edit(&[4], &[4], &current, &[]).is_none(),
            "held by another request"
        );
        Ok(())
    }

    #[test]
    fn tags_transformer() {
        assert_eq!(tags_column(&[]), "none", "empty list");
        assert_eq!(tags_column(&[1, 2]), "1,2", "joined");
    }

    async fn entity(db: &Db) -> anyhow::Result<Entity> {
        Ok(Entity {
            row: db.request_by_id(1).await?.context("request 1")?,
            media: None,
            requested_by: None,
            modified_by: None,
            replaced: 0,
        })
    }

    #[tokio::test]
    async fn a_failed_parent_update_keeps_no_added_season() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("requestedit-save").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[r#"CREATE TRIGGER "refuse_parent" BEFORE UPDATE ON "media_request" BEGIN SELECT RAISE(ABORT, 'parent update refused'); END"#],
        )
        .await?;
        // Season 1 becomes seasons 1 and 2.
        let mut e = entity(db).await?;
        let edit = SeasonEdit {
            keep: e.row.seasons.clone(),
            add: vec![2],
            orphaned: Vec::new(),
            units: 2,
        };
        let sets = [("tvQuotaUnits", Bind::Int(2))];
        assert!(
            save(db, &mut e, &sets, Some(&edit), &Along::default())
                .await
                .is_err(),
            "the parent update fails"
        );
        let seasons = r#"SELECT "seasonNumber" FROM "season_request" WHERE "requestId" = 1 ORDER BY "seasonNumber""#;
        assert_eq!(ints(db, seasons).await?, [1], "season 2 rolled back");
        let units = r#"SELECT "tvQuotaUnits" FROM "media_request" WHERE "id" = 1"#;
        assert_eq!(ints(db, units).await?, [1], "the row as it was");

        scratch::run(db, &[r#"DROP TRIGGER "refuse_parent""#]).await?;
        save(db, &mut e, &sets, Some(&edit), &Along::default()).await?;
        assert_eq!(ints(db, seasons).await?, [1, 2], "saved together");
        assert_eq!(ints(db, units).await?, [2], "two units");
        assert_eq!(
            e.row
                .seasons
                .iter()
                .map(|s| s.season_number)
                .collect::<Vec<_>>(),
            [2],
            "the added season read back"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_after_remove_keeps_the_request() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("requestedit-remove").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[r#"CREATE TRIGGER "refuse_media" BEFORE UPDATE ON "media" BEGIN SELECT RAISE(ABORT, 'media update refused'); END"#],
        )
        .await?;
        let e = entity(db).await?;
        assert!(
            remove_with_hook(db, &e).await.is_err(),
            "the media update fails"
        );
        let requests = r#"SELECT "id" FROM "media_request""#;
        assert_eq!(ints(db, requests).await?, [1], "the delete rolled back");

        scratch::run(db, &[r#"DROP TRIGGER "refuse_media""#]).await?;
        remove_with_hook(db, &e).await?;
        assert!(ints(db, requests).await?.is_empty(), "deleted");
        let status = r#"SELECT "status" FROM "media" WHERE "id" = 1"#;
        assert_eq!(ints(db, status).await?, [1], "the media fell back");
        let season = r#"SELECT "status" FROM "season" WHERE "mediaId" = 1"#;
        assert_eq!(ints(db, season).await?, [1], "and its season");
        Ok(())
    }

    /// Requests 1 (standard) and 2 (labelled server 1) for season 1 of a
    /// series, 3 and 4 the same for a movie, all by an advanced requester.
    async fn edit_kit(tag: &str) -> anyhow::Result<(scratch::Scratch, Kit)> {
        let scratch = scratch::sqlite(tag).await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(db, &scratch::SERVICE_SEASON_ONE).await?;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (2, 'movie', 603, 5)"#,
                r#"INSERT INTO "season" ("seasonNumber", "status", "mediaId") VALUES (2, 5, 1)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "isServiceRequest", "serverId") VALUES (3, 1, 'movie', 2, 1, false, 0), (4, 1, 'movie', 2, 1, true, 1)"#,
            ],
        )
        .await?;
        let servers = serde_json::json!([
            {"id": 0, "is4k": false, "isDefault": true},
            {"id": 1, "is4k": false, "isDefault": false, "buttonLabel": "Dub"},
            {"id": 2, "is4k": false, "isDefault": false}
        ]);
        let kit = Kit::new(
            tag,
            db.clone(),
            serde_json::json!({"radarr": servers, "sonarr": servers}),
        )?;
        Ok((scratch, kit))
    }

    async fn put(
        kit: &Kit,
        id: i64,
        permissions: i64,
        body: Value,
    ) -> anyhow::Result<(u16, Value)> {
        let uri = format!("/api/v1/request/{id}");
        kit.call(
            edit,
            (Method::PUT, &uri),
            Some((1, permissions)),
            Some(body),
        )
        .await
    }

    #[tokio::test]
    async fn an_edit_never_moves_a_request_to_another_copy() -> anyhow::Result<()> {
        use serde_json::json;
        let (scratch, kit) = edit_kit("requestedit-copy").await?;
        let rows = r#"SELECT * FROM "media_request""#;
        let before = scratch.db.rows(rows, &[]).await?;
        for (id, body) in [
            (3, json!({"mediaType": "movie", "serverId": 1})),
            (4, json!({"mediaType": "movie", "serverId": 0})),
            (4, json!({"mediaType": "movie", "serverId": 2})),
            (1, json!({"mediaType": "tv", "seasons": [1], "serverId": 1})),
            (2, json!({"mediaType": "tv", "seasons": [1], "serverId": 0})),
            (
                2,
                json!({"mediaType": "tv", "serverId": 1, "episodeSelection": {"type": "single", "episodeTvdbId": 1}}),
            ),
        ] {
            let (status, answer) = put(&kit, id, REQUEST_ADVANCED, body.clone()).await?;
            assert_eq!(status, 400, "request {id}, {body}: {answer}");
        }
        assert_eq!(scratch.db.rows(rows, &[]).await?, before, "none changed");

        for body in [
            json!({"mediaType": "movie", "serverId": 1, "profileId": 9}),
            json!({"mediaType": "movie", "profileId": 9}),
        ] {
            let (status, answer) = put(&kit, 4, REQUEST_ADVANCED, body.clone()).await?;
            assert_eq!(status, 200, "{body}: {answer}");
            let keys = ["isServiceRequest", "serverId", "profileId"];
            assert_eq!(
                keys.map(|key| answer.get(key).cloned()),
                [Some(json!(true)), Some(json!(1)), Some(json!(9))],
                "its other choices can change: {body}"
            );
        }
        let moved = put(
            &kit,
            3,
            REQUEST_ADVANCED,
            json!({"mediaType": "movie", "serverId": 2}),
        )
        .await?;
        assert_eq!(moved.0, 200, "between ordinary servers");
        Ok(())
    }

    #[tokio::test]
    async fn an_edit_sees_the_seasons_of_its_own_copy() -> anyhow::Result<()> {
        use serde_json::json;
        let (scratch, kit) = edit_kit("requestedit-copy-seasons").await?;
        // Season 2 is there as the original. The owner may not route.
        let body = json!({"mediaType": "tv", "seasons": [1, 2], "serverId": 0});
        for (id, seasons) in [(1, vec![1]), (2, vec![1, 2])] {
            let (status, answer) = put(&kit, id, 32, body.clone()).await?;
            assert_eq!(status, 200, "request {id}: {answer}");
            let held = format!(
                r#"SELECT "seasonNumber" FROM "season_request" WHERE "requestId" = {id} ORDER BY "seasonNumber""#
            );
            assert_eq!(ints(&scratch.db, &held).await?, seasons, "request {id}");
        }
        let servers = r#"SELECT "serverId" FROM "media_request" WHERE "id" = 2"#;
        assert_eq!(ints(&scratch.db, servers).await?, [1], "where it was");
        Ok(())
    }

    #[tokio::test]
    async fn each_copy_is_removed_on_its_own() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("requestedit-remove-service").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(db, &scratch::SERVICE_SEASON_ONE).await?;
        scratch::run(
            db,
            &[r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "isServiceRequest", "serverId") VALUES (3, 2, 'tv', 1, 1, true, 1)"#],
        )
        .await?;
        let media = r#"SELECT * FROM "media""#;
        let seasons = r#"SELECT * FROM "season""#;
        let before = (db.rows(media, &[]).await?, db.rows(seasons, &[]).await?);
        let service = Entity {
            row: db.request_by_id(2).await?.context("request 2")?,
            ..entity(db).await?
        };
        remove_with_hook(db, &service).await?;
        let requests = r#"SELECT "id" FROM "media_request" ORDER BY "id""#;
        assert_eq!(ints(db, requests).await?, [1, 3], "deleted");
        assert_eq!(
            (db.rows(media, &[]).await?, db.rows(seasons, &[]).await?),
            before,
            "the media row and its season as they were"
        );

        // Request 3 is still open, but for the other copy.
        remove_with_hook(db, &entity(db).await?).await?;
        assert_eq!(ints(db, requests).await?, [3], "deleted");
        let status = r#"SELECT "status" FROM "media" WHERE "id" = 1"#;
        assert_eq!(ints(db, status).await?, [1], "the media fell back");
        let season = r#"SELECT "status" FROM "season" WHERE "mediaId" = 1"#;
        assert_eq!(ints(db, season).await?, [1], "and its season");
        Ok(())
    }

    /// Requests 1 and 2 of [`edit_kit`] as one press, by a user with this
    /// many seasons to ask for.
    async fn limited_kit(tag: &str, limit: i64) -> anyhow::Result<(scratch::Scratch, Kit)> {
        let (scratch, kit) = edit_kit(tag).await?;
        scratch::run(
            &scratch.db,
            &[
                r#"UPDATE "media_request" SET "requestGroup" = 'a' WHERE "id" < 3"#,
                r#"UPDATE "media_request" SET "requestGroup" = 'b', "requestedById" = 1 WHERE "id" > 2"#,
                r#"DELETE FROM "season" WHERE "seasonNumber" = 2"#,
                &format!(
                    r#"UPDATE "user" SET "permissions" = 32, "tvQuotaLimit" = {limit}, "movieQuotaLimit" = 1"#
                ),
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions", "movieQuotaLimit", "tvQuotaLimit") VALUES (2, 'other@example.test', '', 32, 1, 1)"#,
            ],
        )
        .await?;
        Ok((scratch, kit))
    }

    #[tokio::test]
    async fn pending_withdrawal_is_atomic_and_cannot_delete_an_approval() -> anyhow::Result<()> {
        let (scratch, kit) = limited_kit("withdraw-group", 4).await?;
        let db = &scratch.db;
        let withdraw = |user| {
            kit.call(
                remove,
                (Method::DELETE, "/api/v1/request/1?pendingGroup=%74rue&"),
                Some(user),
                None,
            )
        };
        let ids = r#"SELECT "id" FROM "media_request" ORDER BY "id""#;
        assert_eq!(withdraw((2, 32)).await?.0, 403);
        db.execute(r#"CREATE TRIGGER stop_delete BEFORE DELETE ON "media_request" WHEN OLD."id" = 1 BEGIN SELECT RAISE(ABORT,'busy'); END"#,&[]).await?;
        assert_eq!(withdraw((1, 32)).await?.0, 500);
        assert_eq!(ints(db, ids).await?, [1, 2, 3, 4]);
        db.execute("DROP TRIGGER stop_delete", &[]).await?;
        db.execute(r#"UPDATE "media_request" SET "status"=2 WHERE "id"=1"#, &[])
            .await?;
        assert_eq!(withdraw((1, MANAGE_REQUESTS)).await?.0, 409);
        assert_eq!(ints(db, ids).await?, [1, 2, 3, 4]);
        db.execute(r#"UPDATE "media_request" SET "status"=1 WHERE "id"=1"#, &[])
            .await?;
        assert_eq!(withdraw((1, 32)).await?.0, 204);
        assert_eq!(ints(db, ids).await?, [3, 4]);
        Ok(())
    }

    #[tokio::test]
    async fn editing_a_press_charges_each_season_once() -> anyhow::Result<()> {
        use serde_json::json;
        let (scratch, kit) = limited_kit("requestedit-press", 2).await?;
        let db = &scratch.db;
        let seasons = |list: Value| json!({"mediaType": "tv", "seasons": list});
        assert_eq!(db.tv_quota_used(1, None).await?, 1, "season 1, twice");
        // As a client edits an entry: one request after the other.
        for list in [json!([1, 2]), json!([1, 3]), json!([4, 5])] {
            for id in [1, 2] {
                let (status, answer) = put(&kit, id, 32, seasons(list.clone())).await?;
                assert_eq!(status, 200, "request {id} to {list}: {answer}");
            }
            assert_eq!(db.tv_quota_used(1, None).await?, 2, "{list}");
        }
        for id in [1, 2] {
            let (status, _) = put(&kit, id, 32, seasons(json!([4, 5, 6]))).await?;
            assert_eq!(status, 403, "request {id}: a third season");
        }
        assert_eq!(db.tv_quota_used(1, None).await?, 2, "as before");
        Ok(())
    }

    #[tokio::test]
    async fn a_press_moves_to_another_user_for_one_charge() -> anyhow::Result<()> {
        use serde_json::json;
        let (scratch, kit) = limited_kit("requestedit-move", 2).await?;
        let db = &scratch.db;
        let admin = 2;
        for id in [1, 2] {
            let body = json!({"mediaType": "tv", "seasons": [1], "userId": 2});
            let (status, answer) = put(&kit, id, admin, body).await?;
            assert_eq!(status, 200, "request {id}: {answer}");
        }
        for id in [3, 4] {
            let body = json!({"mediaType": "movie", "userId": 2});
            let (status, answer) = put(&kit, id, admin, body).await?;
            assert_eq!(status, 200, "request {id}: {answer}");
        }
        assert_eq!(
            (
                db.movie_quota_used(2, None).await?,
                db.tv_quota_used(2, None).await?,
                db.movie_quota_used(1, None).await?,
                db.tv_quota_used(1, None).await?
            ),
            (1, 1, 0, 0),
            "each press once, for the new owner"
        );
        Ok(())
    }

    /// The seasons each of requests 1 and 2 holds, if it is still there.
    async fn held(db: &Db) -> anyhow::Result<[Option<Vec<i64>>; 2]> {
        let mut out = [None, None];
        for (id, slot) in [1, 2].into_iter().zip(&mut out) {
            *slot = db.request_by_id(id).await?.map(|row| {
                let mut seasons: Vec<i64> = row.seasons.iter().map(|s| s.season_number).collect();
                seasons.sort_unstable();
                seasons
            });
        }
        Ok(out)
    }

    #[tokio::test]
    async fn one_edit_changes_the_seasons_of_the_whole_press() -> anyhow::Result<()> {
        use serde_json::json;
        let (scratch, kit) = limited_kit("requestedit-press-once", 2).await?;
        let db = &scratch.db;
        // Whichever of the two is named.
        for (id, list) in [(1, vec![1, 2]), (1, vec![3, 4]), (2, vec![5])] {
            let body = json!({"mediaType": "tv", "seasons": list});
            let (status, answer) = put(&kit, id, 32, body).await?;
            assert_eq!(status, 200, "request {id} to {list:?}: {answer}");
            assert_eq!(answer.get("id"), Some(&json!(id)), "the one named answers");
            let count = i64::try_from(list.len())?;
            assert_eq!(held(db).await?, [Some(list.clone()), Some(list)], "both");
            assert_eq!(db.tv_quota_used(1, None).await?, count, "charged once");
        }
        let body = json!({"mediaType": "tv", "seasons": [1, 2, 3]});
        assert_eq!(put(&kit, 1, 32, body).await?.0, 403, "past the limit");
        assert_eq!(held(db).await?, [Some(vec![5]), Some(vec![5])], "neither");

        // One that is decided keeps its seasons, and they still count.
        scratch::run(
            db,
            &[r#"UPDATE "media_request" SET "status" = 5 WHERE "id" = 2"#],
        )
        .await?;
        let body = json!({"mediaType": "tv", "seasons": [6, 7]});
        assert_eq!(put(&kit, 1, 32, body).await?.0, 403, "5, 6 and 7");
        let body = json!({"mediaType": "tv", "seasons": [5, 6]});
        assert_eq!(put(&kit, 1, 32, body).await?.0, 200, "5 and 6");
        assert_eq!(held(db).await?, [Some(vec![5, 6]), Some(vec![5])], "one");
        assert_eq!(db.tv_quota_used(1, None).await?, 2, "within the limit");
        Ok(())
    }

    #[tokio::test]
    async fn a_version_an_edit_leaves_nothing_for_goes() -> anyhow::Result<()> {
        use serde_json::json;
        let (scratch, kit) = limited_kit("requestedit-press-empty", 5).await?;
        let db = &scratch.db;
        // Season 2 is there as the original.
        scratch::run(
            db,
            &[r#"INSERT INTO "season" ("seasonNumber", "status", "mediaId") VALUES (2, 5, 1)"#],
        )
        .await?;
        let body = json!({"mediaType": "tv", "seasons": [2]});
        assert_eq!(put(&kit, 1, 32, body.clone()).await?.0, 202, "nothing");
        assert_eq!(held(db).await?, [Some(vec![1]), Some(vec![1])], "as before");

        assert_eq!(put(&kit, 2, 32, body).await?.0, 200, "the dub lacks it");
        assert_eq!(
            held(db).await?,
            [None, Some(vec![2])],
            "nothing to wait for"
        );
        let statuses =
            r#"SELECT "status" FROM "season" WHERE "mediaId" = 1 ORDER BY "seasonNumber""#;
        assert_eq!(ints(db, statuses).await?, [1, 5], "season 1 is let go");
        Ok(())
    }

    #[tokio::test]
    async fn a_press_for_several_versions_takes_no_episodes() -> anyhow::Result<()> {
        use serde_json::json;
        let (scratch, kit) = limited_kit("requestedit-press-episodes", 5).await?;
        let body =
            json!({"mediaType": "tv", "episodeSelection": {"type": "single", "episodeTvdbId": 1}});
        let (status, answer) = put(&kit, 1, 32, body).await?;
        assert_eq!(status, 400, "the dub can't follow: {answer}");
        assert_eq!(answer.get("message"), Some(&json!(SEASONS_ONLY)), "says so");
        assert_eq!(
            held(&scratch.db).await?,
            [Some(vec![1]), Some(vec![1])],
            "kept"
        );
        Ok(())
    }

    #[tokio::test]
    async fn one_edit_moves_the_whole_press_to_another_user() -> anyhow::Result<()> {
        use serde_json::json;
        let (scratch, kit) = limited_kit("requestedit-move-once", 2).await?;
        let db = &scratch.db;
        let too_many = json!({"mediaType": "tv", "seasons": [1, 2], "userId": 2});
        assert_eq!(put(&kit, 1, 2, too_many).await?.0, 403, "their limit is 1");
        for (id, body) in [
            (2, json!({"mediaType": "tv", "seasons": [3], "userId": 2})),
            (
                3,
                json!({"mediaType": "movie", "userId": 2, "profileId": 9}),
            ),
        ] {
            let (status, answer) = put(&kit, id, 2, body).await?;
            assert_eq!(status, 200, "request {id}: {answer}");
        }
        let owners = r#"SELECT "requestedById" FROM "media_request" ORDER BY "id""#;
        assert_eq!(ints(db, owners).await?, [2, 2, 2, 2], "all of them");
        assert_eq!(held(db).await?, [Some(vec![3]), Some(vec![3])], "both");
        let profiles =
            r#"SELECT COALESCE("profileId", 0) FROM "media_request" WHERE "id" > 2 ORDER BY "id""#;
        assert_eq!(
            ints(db, profiles).await?,
            [9, 0],
            "the options are one server's"
        );
        Ok(())
    }

    async fn put_first(kit: &Kit, body: Value) -> anyhow::Result<(u16, Value)> {
        kit.call(
            edit,
            (Method::PUT, "/api/v1/request/1"),
            Some((1, 2)),
            Some(body),
        )
        .await
    }

    #[tokio::test]
    async fn keys_an_edit_does_not_know_change_nothing() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("requestedit-keys").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        let kit = Kit::new("requestedit-keys", db.clone(), json!({}))?;
        let (status, _) = put_first(
            &kit,
            json!({
                "mediaType": "tv", "seasons": [1, 2],
                "id": 9, "status": 2, "ignoreQuota": true, "isAutoRequest": true,
            }),
        )
        .await?;
        assert_eq!(status, 200, "edited");
        let row = db.request_by_id(1).await?.context("request 1")?;
        assert_eq!(row.seasons.len(), 2, "the season is added");
        assert_eq!(row.status, PENDING, "not approved by the body");
        assert!(!row.ignore_quota, "no quota bypass from the body");
        assert!(!row.is_auto_request, "nor the auto-request flag");
        Ok(())
    }

    #[tokio::test]
    async fn a_watch_ahead_is_not_saved_for_another_viewer() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("requestedit-viewer").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(
            db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (2, 'other@example.test', '', 32)"#,
                r#"UPDATE "media" SET "tmdbId" = 9310002"#,
            ],
        )
        .await?;
        for language in ["en", "eng"] {
            crate::tmdb::remember_title_for_tests(
                "tv",
                9_310_002,
                language,
                json!({
                    "id": 9_310_002, "name": "T", "genres": [], "original_language": "en",
                    "keywords": {"results": []}, "external_ids": {"tvdb_id": 9410},
                }),
            );
        }
        crate::tvdb::remember_for_tests(
            "/series/9410/extended?meta=episodes&short=true",
            json!({"data": {"seasons": [{"number": 1, "type": {"type": "official"}}]}}),
        );
        crate::tvdb::remember_for_tests(
            "/series/9410/episodes/default/eng?page=0",
            json!({"data": {"episodes": [
                {"id": 9411, "seasonNumber": 1, "number": 1, "name": "One", "aired": "2020-01-01"},
            ]}}),
        );
        let kit = Kit::new(
            "requestedit-viewer",
            db.clone(),
            json!({
                "main": {"partialRequestsEnabled": true},
                "metadataSettings": {"tv": "tvdb", "anime": "tvdb"},
            }),
        )?;
        let body = || {
            json!({
                "mediaType": "tv",
                "episodeSelection": {"type": "watchAhead", "count": 1},
            })
        };
        let held = crate::routes::requestcreate::REQUEST_LOCK.lock().await;
        let transfer = async {
            // The edit has looked the episodes up and waits for the lock.
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            scratch::run(db, &[r#"UPDATE "media_request" SET "requestedById" = 2"#]).await?;
            drop(held);
            anyhow::Ok(())
        };
        let (answer, transferred) = tokio::join!(put_first(&kit, body()), transfer);
        transferred?;
        let (status, json) = answer?;
        assert_eq!(status, 409, "the other viewer is elsewhere: {json}");
        let (status, json) = put_first(&kit, body()).await?;
        assert_eq!(status, 200, "asked again: {json}");
        Ok(())
    }

    #[tokio::test]
    async fn an_edits_episodes_are_looked_up_before_the_lock() -> anyhow::Result<()> {
        let scratch = scratch::sqlite("requestedit-lookup").await?;
        let db = &scratch.db;
        scratch::run(db, &PENDING_SEASON_ONE).await?;
        scratch::run(db, &[r#"UPDATE "media" SET "tmdbId" = 9310001"#]).await?;
        crate::tmdb::remember_title_for_tests(
            "tv",
            9_310_001,
            "en",
            json!({"id": 9_310_001, "name": "T", "keywords": {"results": []}}),
        );
        let kit = Kit::new("requestedit-lookup", db.clone(), json!({}))?;
        let _held = crate::routes::requestcreate::REQUEST_LOCK.lock().await;
        let body = json!({
            "mediaType": "tv",
            "episodeSelection": {"type": "single", "episodeTvdbId": 1},
        });
        let answer =
            tokio::time::timeout(std::time::Duration::from_secs(20), put_first(&kit, body))
                .await??;
        assert_eq!(answer.0, 400, "judged while others request");
        Ok(())
    }
}
