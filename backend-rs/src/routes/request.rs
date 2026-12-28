//! `GET /request`, `GET /request/count` and `GET /request/{id}`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use serde_json::{Map, Value};
use tokio::task::JoinSet;

use super::blocklist::plain_integer;
use super::related::Related;
use super::{Outcome, Ready};
use crate::db::{
    EpisodeRequestRow, MediaRow, RequestListQuery, RequestRow, RequestSort, SeasonRequestRow,
};
use crate::servarr::api_timeout;
use crate::serviceslot::{opted_in, Slot};

type Native<'a> = Pin<Box<dyn Future<Output = Outcome> + Send + 'a>>;

/// `Permission.MANAGE_REQUESTS` and `REQUEST_VIEW`.
const MANAGE_REQUESTS: i64 = 16;
const REQUEST_VIEW: i64 = 16384;

/// `MediaRequestStatus`.
const PENDING: i64 = 1;
const APPROVED: i64 = 2;
const DECLINED: i64 = 3;
const FAILED: i64 = 4;
const COMPLETED: i64 = 5;

/// `MediaStatus` values the `filter` parameter maps to.
const MEDIA_UNKNOWN: i64 = 1;
const MEDIA_PENDING: i64 = 2;
const MEDIA_PROCESSING: i64 = 3;
const MEDIA_PARTIALLY_AVAILABLE: i64 = 4;
const MEDIA_AVAILABLE: i64 = 5;
const MEDIA_DELETED: i64 = 7;

/// The quality profiles of one configured server, or none when the call
/// failed (`serviceErrors` lists those).
pub(super) struct ServerProfiles {
    server: Value,
    profiles: Option<Vec<Value>>,
}

/// `GET /request`: one page of requests with their media, users and the
/// quality profile names from every Radarr and Sonarr server. Those made
/// together for several copies are one entry.
pub(super) fn list<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let user = match ctx.require(0) {
            Ok(user) => user,
            Err(answer) => return *answer,
        };
        let (mut query, page) = match super::params::query(ctx) {
            Some(validated) => match validated_query(&validated) {
                Ok(read) => read,
                Err(why) => return Outcome::forward(why),
            },
            None => match parse_query(ctx.req.uri.query().unwrap_or("")) {
                Ok(query) => {
                    let page = JsPage::of(query.take, query.skip, query.requested_by);
                    (query, page)
                }
                Err(why) => return Outcome::forward(why),
            },
        };
        let sees_all = user.has_permission(MANAGE_REQUESTS | REQUEST_VIEW);
        if !sees_all {
            if page.requested_by.is_some_and(|id| id != user.id) {
                return ctx.error(
                    403,
                    "You do not have permission to view this user's requests.",
                );
            }
            query.requested_by = Some(user.id);
        }
        let db = &ctx.state.db;
        query.take = page.take;
        query.skip = page.skip;
        if let (true, Some(id)) = (sees_all, page.requested_by) {
            query.requested_by = Some(id);
        }
        let (requests, total) = match db.request_list(&query).await {
            Ok(page) => page,
            Err(e) => return Outcome::forward(format!("listing requests failed: {e:#}")),
        };
        if let Some(odd) = requests
            .iter()
            .find(|r| !matches!(r.request_type.as_str(), "movie" | "tv"))
        {
            return Outcome::forward(format!(
                "request {} has the unknown type {:?}",
                odd.id, odd.request_type
            ));
        }
        let media_ids: Vec<i64> = requests.iter().filter_map(|r| r.media_id).collect();
        let mut user_ids: Vec<i64> = Vec::new();
        for request in &requests {
            user_ids.extend(request.requested_by_id);
            user_ids.extend(request.modified_by_id);
        }
        let related = match Related::load(ctx, &media_ids, &user_ids, false).await {
            Ok(related) => related,
            Err(why) => return Outcome::forward(why),
        };
        let groups = match groups_of(ctx, &requests, (!sees_all).then_some(user.id)).await {
            Ok(groups) => groups,
            Err(why) => return Outcome::forward(why),
        };
        let sonarr = profiles(ctx, "/sonarr").await;
        let radarr = profiles(ctx, "/radarr").await;
        let can_remove = user.has_permission(MANAGE_REQUESTS);
        let mut results = Vec::with_capacity(requests.len());
        for request in &requests {
            let servers = if request.request_type == "movie" {
                &radarr
            } else {
                &sonarr
            };
            match request_json(ctx, &related, request, servers, can_remove) {
                Ok(json) => results.push(with_versions(json, request, &related, &groups)),
                Err(why) => return Outcome::forward(why),
            }
        }
        let page_info = page.info(total);
        let mut errors = Map::new();
        errors.insert(String::from("radarr"), service_errors(&radarr, "Radarr"));
        errors.insert(String::from("sonarr"), service_errors(&sonarr, "Sonarr"));
        let mut body = Map::new();
        body.insert(String::from("pageInfo"), Value::Object(page_info));
        body.insert(String::from("results"), Value::Array(results));
        body.insert(String::from("serviceErrors"), Value::Object(errors));
        ctx.json(&Value::Object(body))
    })
}

/// Every request of the groups these are entries for.
async fn groups_of(
    ctx: &Ready<'_>,
    entries: &[RequestRow],
    owner: Option<i64>,
) -> Result<Vec<RequestRow>, String> {
    let groups: Vec<String> = entries
        .iter()
        .filter_map(|r| r.request_group.clone())
        .collect();
    let rows = ctx.state.db.requests_in_groups(&groups).await;
    let mut rows = rows.map_err(|e| format!("loading the request groups failed: {e:#}"))?;
    if let Some(id) = owner {
        rows.retain(|r| r.requested_by_id == Some(id));
    }
    Ok(rows)
}

/// An entry of a list with the `versions` it stands for, when it is a group
/// of requests made together; any other entry as it is.
fn with_versions(
    mut entry: Value,
    request: &RequestRow,
    related: &Related,
    groups: &[RequestRow],
) -> Value {
    let (Some(_), Some(out)) = (&request.request_group, entry.as_object_mut()) else {
        return entry;
    };
    let versions = groups
        .iter()
        .filter(|r| r.request_group == request.request_group)
        .map(|r| {
            let media = r.media_id.and_then(|id| related.media.get(&id));
            let mut version = Map::new();
            version.insert(String::from("requestId"), Value::from(r.id));
            version.insert(
                String::from("serviceId"),
                match r.slot() {
                    Slot::Service(id) => Value::from(id),
                    Slot::Standard | Slot::Uhd => Value::Null,
                },
            );
            version.insert(String::from("status"), Value::from(r.status));
            version.insert(
                String::from("mediaStatus"),
                Value::from(media.map_or(MEDIA_UNKNOWN, |m| m.status_in(r.slot()))),
            );
            if r.request_type == "tv" {
                // Each version was only asked for the seasons it lacked.
                version.insert(String::from("seasons"), seasons_json(&r.seasons));
            }
            Value::Object(version)
        })
        .collect();
    out.insert(String::from("versions"), Value::Array(versions));
    entry
}

/// One request of a list: the entity spread with `profileName` (when a
/// server in `servers` knows the profile) and, when `can_remove`,
/// `canRemove`.
pub(super) fn request_json(
    ctx: &Ready<'_>,
    related: &Related,
    request: &RequestRow,
    servers: &[ServerProfiles],
    can_remove: bool,
) -> Result<Value, String> {
    let mut out = Map::new();
    columns(&mut out, request);
    out.insert(
        String::from("media"),
        related.media_json(ctx, request.media_id, false),
    );
    out.insert(String::from("seasons"), seasons_json(&request.seasons));
    out.insert(String::from("episodes"), episodes_json(&request.episodes));
    out.insert(
        String::from("modifiedBy"),
        related.user_json(request.modified_by_id)?,
    );
    out.insert(
        String::from("requestedBy"),
        related.user_json(request.requested_by_id)?,
    );
    out.insert(String::from("seasonCount"), count_of(&request.seasons));
    if let Some(name) = profile_name(servers, request) {
        out.insert(String::from("profileName"), name);
    }
    if can_remove {
        let media = request.media_id.and_then(|id| related.media.get(&id));
        let configured = (!request.is_service_request || ctx.authenticated(super::ADMIN).is_ok())
            && removable(servers, request, media);
        out.insert(String::from("canRemove"), Value::Bool(configured));
    }
    Ok(Value::Object(out))
}

/// Whether the server holding the requested copy is still configured: the
/// one recorded for the media, or a service request's own.
fn removable(servers: &[ServerProfiles], request: &RequestRow, media: Option<&MediaRow>) -> bool {
    let service_id = match request.slot() {
        Slot::Service(id) => Some(id),
        Slot::Uhd => media.and_then(|m| m.service_id4k),
        Slot::Standard => media.and_then(|m| m.service_id),
    };
    servers.iter().any(|s| {
        s.server
            .get("id")
            .and_then(Value::as_i64)
            .is_some_and(|id| Some(id) == service_id)
            && opted_in(&s.server) == request.is_service_request
    })
}

/// `GET /user/{id}/requests`: the user's requests, newest first, as the
/// list route prints them but without profile names or `canRemove`.
pub(super) fn of_user<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let viewer = match ctx.require(0) {
            Ok(user) => user,
            Err(answer) => return *answer,
        };
        let page = match super::params::query(ctx) {
            Some(q) => match super::params::take_skip(&q, 20) {
                Ok((take, skip)) => JsPage::of(take, skip, None),
                Err(why) => return Outcome::forward(why),
            },
            None => match parse_page(ctx.req.uri.query().unwrap_or("")) {
                Ok((take, skip)) => JsPage::of(take, skip, None),
                Err(why) => return Outcome::forward(why),
            },
        };
        // `findOne({ where: { id: Number(req.params.id) } })`.
        let id = match super::params::path_int(ctx, 1) {
            Ok(id) => id,
            Err(why) => return Outcome::forward(why),
        };
        match ctx.state.db.user(id).await {
            Ok(Some(_)) => {}
            Ok(None) => return ctx.error(404, "User not found."),
            Err(e) => return Outcome::forward(format!("loading user {id} failed: {e:#}")),
        }
        if id != viewer.id && !viewer.has_permission(MANAGE_REQUESTS | REQUEST_VIEW) {
            return ctx.error(
                403,
                "You do not have permission to view this user's requests.",
            );
        }
        let (requests, total) = match ctx
            .state
            .db
            .requests_of_user(id, page.take, page.skip)
            .await
        {
            Ok(page) => page,
            Err(e) => {
                return Outcome::forward(format!("listing the user's requests failed: {e:#}"))
            }
        };
        let media_ids: Vec<i64> = requests.iter().filter_map(|r| r.media_id).collect();
        let mut user_ids: Vec<i64> = Vec::new();
        for request in &requests {
            user_ids.extend(request.requested_by_id);
            user_ids.extend(request.modified_by_id);
        }
        let related = match Related::load(ctx, &media_ids, &user_ids, false).await {
            Ok(related) => related,
            Err(why) => return Outcome::forward(why),
        };
        let groups = match groups_of(
            ctx,
            &requests,
            (!viewer.has_permission(MANAGE_REQUESTS | REQUEST_VIEW)).then_some(viewer.id),
        )
        .await
        {
            Ok(groups) => groups,
            Err(why) => return Outcome::forward(why),
        };
        let mut results = Vec::with_capacity(requests.len());
        for request in &requests {
            match request_json(ctx, &related, request, &[], false) {
                Ok(json) => results.push(with_versions(json, request, &related, &groups)),
                Err(why) => return Outcome::forward(why),
            }
        }
        let page_info = page.info(total);
        let mut body = Map::new();
        body.insert(String::from("pageInfo"), Value::Object(page_info));
        body.insert(String::from("results"), Value::Array(results));
        ctx.json(&Value::Object(body))
    })
}

/// `pageSize`, `skip` and `requestedBy` as the handlers read them.
struct JsPage {
    take: i64,
    skip: i64,
    /// `requestedBy` when truthy.
    requested_by: Option<i64>,
}

impl JsPage {
    const fn of(take: i64, skip: i64, requested_by: Option<i64>) -> Self {
        Self {
            take,
            skip,
            requested_by,
        }
    }

    /// `{ pages, pageSize, results, page }`.
    fn info(&self, total: i64) -> Map<String, Value> {
        super::params::page_info(self.take, self.skip, total)
    }
}

/// The list handler's reading of what the validator left: the numbers
/// as `x ? Number(x) : default`, the `filter` switches, `sort`,
/// `sortDirection` and `mediaType || 'all'`.
fn validated_query(q: &Map<String, Value>) -> Result<(RequestListQuery, JsPage), super::Fallback> {
    let (take, skip) = super::params::take_skip(q, 10)?;
    let requested_by =
        super::params::int(q.get("requestedBy"), "requestedBy")?.filter(|id| *id != 0);
    let mut query = parse_query("").unwrap_or_else(|_| RequestListQuery {
        statuses: Vec::new(),
        media_statuses: Vec::new(),
        sort: RequestSort::Id,
        ascending: false,
        requested_by: None,
        media_type: None,
        take: 10,
        skip: 0,
    });
    if let Some(Filter::Narrow(statuses, media)) =
        q.get("filter").and_then(Value::as_str).map(filter_statuses)
    {
        query.statuses = statuses;
        if let Some(media) = media {
            query.media_statuses = media;
        }
    }
    query.sort = match q.get("sort").and_then(Value::as_str) {
        Some("modified") => RequestSort::UpdatedAt,
        Some("added") => RequestSort::CreatedAt,
        _ => RequestSort::Id,
    };
    query.ascending = q.get("sortDirection").and_then(Value::as_str) == Some("asc");
    query.media_type = match q.get("mediaType").and_then(Value::as_str) {
        Some(kind @ ("movie" | "tv")) => Some(kind.to_owned()),
        Some(_) | None => None,
    };
    Ok((query, JsPage::of(take, skip, requested_by)))
}

/// `take` (default 20, `0` counts as unset) and `skip`, both plain
/// non-negative integers; anything else goes to Node.
fn parse_page(raw: &str) -> Result<(i64, i64), String> {
    let (mut take, mut skip) = (20, 0);
    let mut seen: Vec<&str> = Vec::new();
    let forward = |why: &str| Err(why.to_owned());
    for pair in raw.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if seen.contains(&key) {
            return forward("a repeated query key");
        }
        seen.push(key);
        let Some(value) = super::user::decode_query_value(value) else {
            return forward("a reserved or malformed character in a query value");
        };
        match key {
            "take" => match plain_integer(&value) {
                Some(0) => {}
                Some(n) => take = n,
                None => return forward("take must be a non-negative integer"),
            },
            "skip" => match plain_integer(&value) {
                Some(n) => skip = n,
                None => return forward("skip must be a non-negative integer"),
            },
            _ => return forward("an unknown query key"),
        }
    }
    Ok((take, skip))
}

/// `GET /request/count`.
pub(super) fn count<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        if let Err(why) = ctx
            .no_query()
            .and_then(|()| ctx.authenticated(0).map(|_| ()))
        {
            return Outcome::forward(why);
        }
        let counts = match ctx.state.db.request_counts().await {
            Ok(counts) => counts,
            Err(e) => return Outcome::forward(format!("counting requests failed: {e:#}")),
        };
        let mut out = Map::new();
        for (key, value) in [
            ("total", counts.total),
            ("movie", counts.movie),
            ("tv", counts.tv),
            ("pending", counts.pending),
            ("approved", counts.approved),
            ("declined", counts.declined),
            ("processing", counts.processing),
            ("available", counts.available),
            ("completed", counts.completed),
        ] {
            out.insert(String::from(key), Value::from(value));
        }
        ctx.json(&Value::Object(out))
    })
}

/// `GET /request/{id}`: one request as `findOneOrFail` with its eager
/// relations loads it: the users carry their settings, the media its
/// seasons.
pub(super) fn detail<'a>(ctx: &'a Ready<'a>) -> Native<'a> {
    Box::pin(async move {
        let user = match ctx.no_query().and_then(|()| ctx.authenticated(0)) {
            Ok(user) => user,
            Err(why) => return Outcome::forward(why),
        };
        let id = match super::params::path_int(ctx, 0) {
            Ok(id) => id,
            Err(why) => return Outcome::forward(why),
        };
        let request = match ctx.state.db.request_by_id(id).await {
            Ok(Some(request)) => request,
            Ok(None) => return ctx.error(404, "Request not found."),
            Err(e) => return Outcome::forward(format!("loading request {id} failed: {e:#}")),
        };
        if request.requested_by_id != Some(user.id)
            && !user.has_permission(MANAGE_REQUESTS | REQUEST_VIEW)
        {
            return ctx.error(403, "You do not have permission to view this request.");
        }
        let media_ids: Vec<i64> = request.media_id.into_iter().collect();
        let user_ids: Vec<i64> = [request.requested_by_id, request.modified_by_id]
            .into_iter()
            .flatten()
            .collect();
        let related = match Related::load(ctx, &media_ids, &user_ids, true).await {
            Ok(related) => related,
            Err(why) => return Outcome::forward(why),
        };
        let request = &request;
        let mut out = Map::new();
        columns(&mut out, request);
        let requested_by = match related.user_json(request.requested_by_id) {
            Ok(json) => json,
            Err(why) => return Outcome::forward(why),
        };
        out.insert(String::from("requestedBy"), requested_by);
        let modified_by = match related.user_json(request.modified_by_id) {
            Ok(json) => json,
            Err(why) => return Outcome::forward(why),
        };
        out.insert(String::from("modifiedBy"), modified_by);
        out.insert(
            String::from("media"),
            related.media_json(ctx, request.media_id, true),
        );
        out.insert(String::from("seasons"), seasons_json(&request.seasons));
        out.insert(String::from("episodes"), episodes_json(&request.episodes));
        out.insert(String::from("seasonCount"), count_of(&request.seasons));
        ctx.json(&Value::Object(out))
    })
}

/// The entity's own columns, in declaration order.
pub(super) fn columns(out: &mut Map<String, Value>, r: &RequestRow) {
    let text = |v: &Option<String>| v.as_deref().map_or(Value::Null, Value::from);
    let number = |v: Option<i64>| v.map_or(Value::Null, Value::from);
    out.insert(String::from("id"), Value::from(r.id));
    out.insert(String::from("status"), Value::from(r.status));
    out.insert(String::from("createdAt"), text(&r.created_at));
    out.insert(String::from("updatedAt"), text(&r.updated_at));
    out.insert(String::from("type"), Value::from(r.request_type.as_str()));
    out.insert(
        String::from("episodeSelectionType"),
        text(&r.episode_selection_type),
    );
    out.insert(
        String::from("episodeStartTvdbId"),
        number(r.episode_start_tvdb_id),
    );
    out.insert(
        String::from("episodeEndTvdbId"),
        number(r.episode_end_tvdb_id),
    );
    out.insert(String::from("watchAheadCount"), number(r.watch_ahead_count));
    out.insert(
        String::from("watchAheadInactiveAt"),
        text(&r.watch_ahead_inactive_at),
    );
    out.insert(
        String::from("ongoingEpisodeRequestKey"),
        text(&r.ongoing_episode_request_key),
    );
    out.insert(String::from("tvQuotaUnits"), Value::from(r.tv_quota_units));
    out.insert(String::from("is4k"), Value::Bool(r.is4k));
    // Only on service requests and those of a group, so an install without
    // a labelled server answers as it always did.
    if r.is_service_request {
        out.insert(String::from("isServiceRequest"), Value::Bool(true));
    }
    if let Some(group) = &r.request_group {
        out.insert(String::from("requestGroup"), Value::from(group.as_str()));
    }
    out.insert(String::from("serverId"), opt_int(r.server_id));
    out.insert(String::from("profileId"), opt_int(r.profile_id));
    out.insert(String::from("rootFolder"), text(&r.root_folder));
    out.insert(
        String::from("languageProfileId"),
        opt_int(r.language_profile_id),
    );
    out.insert(
        String::from("metadataLanguageId"),
        opt_int(r.metadata_language_id),
    );
    out.insert(String::from("tags"), tags_json(r.tags.as_deref()));
    out.insert(
        String::from("isAutoRequest"),
        Value::Bool(r.is_auto_request),
    );
    out.insert(String::from("ignoreQuota"), Value::Bool(r.ignore_quota));
}

/// The `tags` column transformer: null or empty stays null, `none` is an
/// empty list, anything else is split on commas and read with `Number()`.
pub fn tags_json(stored: Option<&str>) -> Value {
    match stored {
        None | Some("") => Value::Null,
        Some("none") => Value::Array(Vec::new()),
        Some(list) => Value::Array(list.split(',').map(js_number).collect()),
    }
}

/// `Number(text)` as JSON prints it: an integer, a float, or null for NaN.
fn js_number(text: &str) -> Value {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Value::from(0);
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        return Value::from(n);
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|f| f.is_finite())
        .map_or(Value::Null, Value::from)
}

pub(super) fn seasons_json(seasons: &[SeasonRequestRow]) -> Value {
    let text = |v: &Option<String>| v.as_deref().map_or(Value::Null, Value::from);
    Value::Array(
        seasons
            .iter()
            .map(|s| {
                let mut out = Map::new();
                out.insert(String::from("id"), Value::from(s.id));
                out.insert(String::from("seasonNumber"), Value::from(s.season_number));
                out.insert(String::from("status"), Value::from(s.status));
                out.insert(String::from("createdAt"), text(&s.created_at));
                out.insert(String::from("updatedAt"), text(&s.updated_at));
                Value::Object(out)
            })
            .collect(),
    )
}

pub(super) fn episodes_json(episodes: &[EpisodeRequestRow]) -> Value {
    let text = |v: &Option<String>| v.as_deref().map_or(Value::Null, Value::from);
    Value::Array(
        episodes
            .iter()
            .map(|e| {
                let mut out = Map::new();
                out.insert(String::from("id"), Value::from(e.id));
                out.insert(String::from("tvdbId"), Value::from(e.tvdb_id));
                out.insert(String::from("seasonNumber"), Value::from(e.season_number));
                out.insert(String::from("episodeNumber"), Value::from(e.episode_number));
                out.insert(String::from("title"), text(&e.title));
                out.insert(String::from("airDate"), text(&e.air_date));
                out.insert(String::from("status"), Value::from(e.status));
                out.insert(
                    String::from("searchTriggeredAt"),
                    text(&e.search_triggered_at),
                );
                out.insert(String::from("monitoredAt"), text(&e.monitored_at));
                out.insert(String::from("unmonitoredAt"), text(&e.unmonitored_at));
                out.insert(String::from("createdAt"), text(&e.created_at));
                out.insert(String::from("updatedAt"), text(&e.updated_at));
                Value::Object(out)
            })
            .collect(),
    )
}

/// `@RelationCount` over `seasons`.
pub(super) fn count_of(seasons: &[SeasonRequestRow]) -> Value {
    Value::from(i64::try_from(seasons.len()).unwrap_or(i64::MAX))
}

/// `getProfiles` for every server in a settings section, all at once as
/// `Promise.all` runs them, in the section's order.
async fn profiles(ctx: &Ready<'_>, section: &str) -> Vec<ServerProfiles> {
    let servers: Vec<Value> = ctx
        .settings
        .get(section)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let timeout = api_timeout(&ctx.settings);
    let mut set = JoinSet::new();
    for (index, server) in servers.iter().cloned().enumerate() {
        let client = ctx.state.servarr.clone();
        set.spawn(async move {
            let profiles = client.profiles(&server, timeout).await.ok();
            (index, profiles)
        });
    }
    let mut fetched: HashMap<usize, Option<Vec<Value>>> = HashMap::new();
    while let Some(done) = set.join_next().await {
        if let Ok((index, profiles)) = done {
            fetched.insert(index, profiles);
        }
    }
    servers
        .into_iter()
        .enumerate()
        .map(|(index, server)| ServerProfiles {
            profiles: fetched.remove(&index).flatten(),
            server,
        })
        .collect()
}

/// The name of the request's quality profile on its server, when both are
/// known.
fn profile_name(servers: &[ServerProfiles], request: &RequestRow) -> Option<Value> {
    let server = servers.iter().find(|s| {
        request
            .server_id
            .is_some_and(|id| s.server.get("id").and_then(Value::as_i64) == Some(id))
    })?;
    let profile = server.profiles.as_ref()?.iter().find(|p| {
        request
            .profile_id
            .is_some_and(|id| p.get("id").and_then(Value::as_i64) == Some(id))
    })?;
    profile.get("name").cloned()
}

/// A nullable integer column as JSON.
fn opt_int(n: Option<i64>) -> Value {
    n.map_or(Value::Null, Value::from)
}

/// `serviceErrors`: the servers whose profiles couldn't be fetched.
fn service_errors(servers: &[ServerProfiles], kind: &str) -> Value {
    Value::Array(
        servers
            .iter()
            .filter(|s| s.profiles.is_none())
            .map(|s| {
                let id = s.server.get("id").cloned().unwrap_or(Value::Null);
                let name = s.server.get("name");
                let name = if crate::settings::public::truthy(name) {
                    crate::media::js_string(name).into_owned()
                } else {
                    format!("{kind} {}", crate::media::js_string(s.server.get("id")))
                };
                let mut out = Map::new();
                out.insert(String::from("id"), id);
                out.insert(String::from("name"), Value::from(name));
                Value::Object(out)
            })
            .collect(),
    )
}

/// The query as the validator and the handler read it. `take`, `skip` and
/// `requestedBy` have to be plain non-negative integers (`0` counts as
/// unset, as it is falsy); `filter`, `sort`, `sortDirection` and
/// `mediaType` stay in their enums. Anything else goes to Node.
fn parse_query(raw: &str) -> Result<RequestListQuery, String> {
    let mut query = RequestListQuery {
        statuses: vec![PENDING, APPROVED, DECLINED, FAILED, COMPLETED],
        media_statuses: vec![
            MEDIA_UNKNOWN,
            MEDIA_PENDING,
            MEDIA_PROCESSING,
            MEDIA_PARTIALLY_AVAILABLE,
            MEDIA_AVAILABLE,
            MEDIA_DELETED,
        ],
        // The spec's default `sort=added`.
        sort: RequestSort::CreatedAt,
        ascending: false,
        requested_by: None,
        media_type: None,
        take: 10,
        skip: 0,
    };
    let mut seen: Vec<&str> = Vec::new();
    let forward = |why: &str| Err(why.to_owned());
    for pair in raw.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if seen.contains(&key) {
            return forward("a repeated query key");
        }
        seen.push(key);
        let Some(value) = super::user::decode_query_value(value) else {
            return forward("a reserved or malformed character in a query value");
        };
        match key {
            "take" => match plain_integer(&value) {
                Some(0) => {}
                Some(n) => query.take = n,
                None => return forward("take must be a non-negative integer"),
            },
            "skip" => match plain_integer(&value) {
                Some(n) => query.skip = n,
                None => return forward("skip must be a non-negative integer"),
            },
            "requestedBy" => match plain_integer(&value) {
                Some(0) => {}
                Some(n) => query.requested_by = Some(n),
                None => return forward("requestedBy must be a non-negative integer"),
            },
            "filter" => match filter_statuses(&value) {
                Filter::Narrow(statuses, media) => {
                    query.statuses = statuses;
                    if let Some(media) = media {
                        query.media_statuses = media;
                    }
                }
                Filter::Everything => {}
                Filter::Unknown => return forward("filter outside the enum"),
            },
            "sort" => {
                query.sort = match value.as_str() {
                    "added" => RequestSort::CreatedAt,
                    "modified" => RequestSort::UpdatedAt,
                    _ => return forward("sort outside the enum"),
                };
            }
            "sortDirection" => {
                query.ascending = match value.as_str() {
                    "asc" => true,
                    "desc" => false,
                    _ => return forward("sortDirection outside the enum"),
                };
            }
            "mediaType" => {
                query.media_type = match value.as_str() {
                    "all" => None,
                    "movie" | "tv" => Some(value.clone()),
                    _ => return forward("mediaType outside the enum"),
                };
            }
            _ => return forward("an unknown query key"),
        }
    }
    Ok(query)
}

/// What a `filter` value selects.
enum Filter {
    /// Request statuses and, when the filter narrows it, media statuses.
    Narrow(Vec<i64>, Option<Vec<i64>>),
    /// `all`: the defaults.
    Everything,
    /// Outside the enum: the validator answers 400.
    Unknown,
}

/// The two `switch (req.query.filter)` blocks.
fn filter_statuses(value: &str) -> Filter {
    let in_progress = || {
        vec![
            MEDIA_UNKNOWN,
            MEDIA_PENDING,
            MEDIA_PROCESSING,
            MEDIA_PARTIALLY_AVAILABLE,
        ]
    };
    match value {
        "all" => Filter::Everything,
        "approved" => Filter::Narrow(vec![APPROVED], None),
        "processing" => Filter::Narrow(vec![APPROVED], Some(in_progress())),
        "pending" => Filter::Narrow(vec![PENDING], None),
        "unavailable" => Filter::Narrow(vec![PENDING, APPROVED], Some(in_progress())),
        "failed" => Filter::Narrow(vec![FAILED], None),
        "completed" => Filter::Narrow(vec![COMPLETED], None),
        "available" => Filter::Narrow(vec![COMPLETED], Some(vec![MEDIA_AVAILABLE])),
        "deleted" => Filter::Narrow(vec![COMPLETED], Some(vec![MEDIA_DELETED])),
        _ => Filter::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn query_parsing() {
        let q = parse_query("filter=processing&sort=modified&sortDirection=asc&requestedBy=2&mediaType=tv&take=5&skip=5").ok();
        assert_eq!(
            q,
            Some(RequestListQuery {
                statuses: vec![APPROVED],
                media_statuses: vec![
                    MEDIA_UNKNOWN,
                    MEDIA_PENDING,
                    MEDIA_PROCESSING,
                    MEDIA_PARTIALLY_AVAILABLE
                ],
                sort: RequestSort::UpdatedAt,
                ascending: true,
                requested_by: Some(2),
                media_type: Some(String::from("tv")),
                take: 5,
                skip: 5,
            }),
            "explicit values"
        );
        assert_eq!(
            parse_query(
                "filter=all&requestedBy=0&take=0&mediaType=all&sort=added&sortDirection=desc"
            )
            .ok(),
            parse_query("").ok(),
            "the falsy and default values"
        );
        assert_eq!(
            parse_query("filter=available")
                .ok()
                .map(|q| (q.statuses, q.media_statuses)),
            Some((vec![COMPLETED], vec![MEDIA_AVAILABLE])),
            "available narrows the media status too"
        );
        assert_eq!(
            parse_query("sort=added").ok().map(|q| q.sort),
            Some(RequestSort::CreatedAt),
            "added sorts by creation date"
        );
        for raw in [
            "take=-1",
            "requestedBy=x",
            "filter=",
            "sort=id",
            "sortDirection=up",
            "mediaType=book",
            "x=1",
        ] {
            assert!(parse_query(raw).is_err(), "{raw} is forwarded");
        }
    }

    #[test]
    fn tags_transformer() {
        assert_eq!(tags_json(None), Value::Null, "null");
        assert_eq!(tags_json(Some("")), Value::Null, "empty is falsy");
        assert_eq!(tags_json(Some("none")), json!([]), "none");
        assert_eq!(tags_json(Some("1,2")), json!([1, 2]), "numbers");
        assert_eq!(
            tags_json(Some("1,x")),
            json!([1, null]),
            "NaN prints as null"
        );
    }

    #[test]
    fn profile_lookup() {
        let servers = vec![
            ServerProfiles {
                server: json!({"id": 0, "name": ""}),
                profiles: Some(vec![json!({"id": 1, "name": "Any"})]),
            },
            ServerProfiles {
                server: json!({"id": 1, "name": "4K"}),
                profiles: None,
            },
        ];
        let request = RequestRow {
            server_id: Some(0.into()),
            profile_id: Some(1.into()),
            ..RequestRow::default()
        };
        assert_eq!(
            profile_name(&servers, &request),
            Some(json!("Any")),
            "found"
        );
        let other = RequestRow {
            server_id: Some(1.into()),
            profile_id: Some(1.into()),
            ..RequestRow::default()
        };
        assert_eq!(profile_name(&servers, &other), None, "server failed");
        assert_eq!(
            service_errors(&servers, "Radarr"),
            json!([{"id": 1, "name": "4K"}]),
            "only the failed server"
        );
        let unnamed = vec![ServerProfiles {
            server: json!({"id": 3, "name": ""}),
            profiles: None,
        }];
        assert_eq!(
            service_errors(&unnamed, "Radarr"),
            json!([{"id": 3, "name": "Radarr 3"}]),
            "fallback name"
        );
    }

    #[test]
    fn files_are_removable_while_their_server_is_configured() {
        let servers = |labelled: i64| -> Vec<ServerProfiles> {
            [
                json!({"id": 0, "isDefault": true}),
                json!({"id": labelled, "buttonLabel": "Dub"}),
            ]
            .into_iter()
            .map(|server| ServerProfiles {
                server,
                profiles: None,
            })
            .collect()
        };
        let service = RequestRow {
            is_service_request: true,
            server_id: Some(1),
            ..RequestRow::default()
        };
        // The original sits on server 0; the dub request goes by its own.
        let media = MediaRow {
            service_id: Some(0),
            ..MediaRow::default()
        };
        assert!(removable(&servers(1), &service, Some(&media)), "its server");
        assert!(!removable(&servers(2), &service, Some(&media)), "deleted");
        let standard = RequestRow {
            server_id: Some(1),
            ..RequestRow::default()
        };
        assert!(removable(&servers(1), &standard, Some(&media)), "server 0");
        assert!(
            !removable(&servers(1), &standard, Some(&MediaRow::default())),
            "no server recorded"
        );
    }

    #[test]
    fn only_a_service_request_says_so() {
        let keys = |request: &RequestRow| {
            let mut out = Map::new();
            columns(&mut out, request);
            out
        };
        let standard = keys(&RequestRow::default());
        assert!(
            !standard.contains_key("isServiceRequest"),
            "an install without a labelled server answers as before"
        );
        let service = keys(&RequestRow {
            is_service_request: true,
            server_id: Some(1),
            ..RequestRow::default()
        });
        assert_eq!(service.get("isServiceRequest"), Some(&json!(true)), "sent");
        assert_eq!(service.get("is4k"), Some(&json!(false)), "beside is4k");
    }

    use crate::dbtx::scratch;
    use crate::routes::testkit::Kit;

    /// Two users and, for a movie each has asked for: requests 1 and 2 made
    /// together (standard and server 1), 3 alone, 4 and 5 together by user
    /// 2, 6 for server 1 alone.
    async fn list_kit(tag: &str) -> anyhow::Result<(scratch::Scratch, Kit)> {
        let scratch = scratch::sqlite(tag).await?;
        scratch::run(
            &scratch.db,
            &[
                r#"INSERT INTO "user" ("id", "email", "avatar", "permissions") VALUES (1, 'admin@example.test', '', 2), (2, 'user@example.test', '', 32)"#,
                r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status") VALUES (1, 'movie', 11, 5), (2, 'movie', 12, 2), (3, 'tv', 13, 3), (4, 'movie', 14, 5)"#,
                r#"INSERT INTO "media_service_status" ("mediaId", "serviceId", "status") VALUES (1, 1, 3), (4, 1, 5)"#,
                r#"INSERT INTO "media_request" ("id", "status", "type", "mediaId", "requestedById", "isServiceRequest", "serverId", "requestGroup", "createdAt", "updatedAt") VALUES
                    (1, 5, 'movie', 1, 1, false, NULL, 'a', '2026-01-01 00:00:00', '2026-01-01 00:00:00'),
                    (2, 2, 'movie', 1, 1, true, 1, 'a', '2026-01-01 00:00:00', '2026-01-09 00:00:00'),
                    (3, 1, 'movie', 2, 1, false, NULL, NULL, '2026-01-02 00:00:00', '2026-01-02 00:00:00'),
                    (4, 1, 'tv', 3, 2, false, NULL, 'b', '2026-01-03 00:00:00', '2026-01-03 00:00:00'),
                    (5, 1, 'tv', 3, 2, true, 1, 'b', '2026-01-03 00:00:00', '2026-01-03 00:00:00'),
                    (6, 5, 'movie', 4, 2, true, 1, NULL, '2026-01-04 00:00:00', '2026-01-04 00:00:00')"#,
                r#"INSERT INTO "season_request" ("id", "seasonNumber", "status", "requestId", "createdAt", "updatedAt") VALUES
                    (1, 3, 1, 4, '2026-01-03 00:00:00', '2026-01-03 00:00:00'),
                    (2, 1, 1, 5, '2026-01-03 00:00:00', '2026-01-03 00:00:00'),
                    (3, 3, 1, 5, '2026-01-03 00:00:00', '2026-01-03 00:00:00')"#,
            ],
        )
        .await?;
        let kit = Kit::new(tag, scratch.db.clone(), json!({}))?;
        Ok((scratch, kit))
    }

    /// The ids `GET` answers with, and `pageInfo.results`.
    async fn ids(
        kit: &Kit,
        native: super::super::Native,
        uri: &str,
        user: (i64, i64),
    ) -> anyhow::Result<(Vec<i64>, Option<i64>)> {
        let call = (axum::http::Method::GET, uri);
        let (status, answer) = kit.call(native, call, Some(user), None).await?;
        assert_eq!(status, 200, "{uri}: {answer}");
        let results = answer.get("results").and_then(Value::as_array);
        Ok((
            results
                .into_iter()
                .flatten()
                .filter_map(|r| r.get("id").and_then(Value::as_i64))
                .collect(),
            answer.pointer("/pageInfo/results").and_then(Value::as_i64),
        ))
    }

    const ADMIN: (i64, i64) = (1, 2);
    const USER: (i64, i64) = (2, 32);

    #[tokio::test]
    async fn requests_made_together_are_one_entry() -> anyhow::Result<()> {
        let (_scratch, kit) = list_kit("request-groups").await?;
        for (query, user, expected, total) in [
            ("", ADMIN, vec![6, 4, 3, 1], 4),
            ("?take=2", ADMIN, vec![6, 4], 4),
            ("?take=2&skip=2", ADMIN, vec![3, 1], 4),
            // Request 2 changed last, and its entry with it.
            ("?sort=modified", ADMIN, vec![1, 6, 4, 3], 4),
            (
                "?sort=modified&sortDirection=asc",
                ADMIN,
                vec![3, 4, 6, 1],
                4,
            ),
            ("?filter=pending", ADMIN, vec![4, 3], 2),
            // Of a group, the request the filter selects.
            ("?filter=processing", ADMIN, vec![2], 1),
            ("?filter=approved", ADMIN, vec![2], 1),
            ("?filter=completed", ADMIN, vec![6, 1], 2),
            ("?filter=available", ADMIN, vec![6, 1], 2),
            ("?requestedBy=2", ADMIN, vec![6, 4], 2),
            ("?mediaType=tv", ADMIN, vec![4], 1),
            ("", USER, vec![6, 4], 2),
        ] {
            let uri = format!("/api/v1/request{query}");
            assert_eq!(
                ids(&kit, list, &uri, user).await?,
                (expected, Some(total)),
                "{uri} by {}",
                user.0
            );
        }
        for (query, expected) in [("", vec![6, 4]), ("?take=1&skip=1", vec![4])] {
            let uri = format!("/api/v1/user/2/requests{query}");
            assert_eq!(
                ids(&kit, of_user, &uri, USER).await?,
                (expected, Some(2)),
                "{uri}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn grouped_versions_respect_reassignment() -> anyhow::Result<()> {
        let (scratch, kit) = list_kit("group-reassigned").await?;
        scratch
            .db
            .execute(
                r#"UPDATE "media_request" SET "requestedById" = 1 WHERE "id" = 5"#,
                &[],
            )
            .await?;
        let list: super::super::Native = list;
        for (route, uri, viewer, full) in [
            (list, "/api/v1/request", USER, false),
            (of_user, "/api/v1/user/2/requests", USER, false),
            (list, "/api/v1/request", ADMIN, true),
            (of_user, "/api/v1/user/2/requests", ADMIN, true),
        ] {
            let (status, page) = kit
                .call(route, (axum::http::Method::GET, uri), Some(viewer), None)
                .await?;
            assert_eq!(status, 200);
            let entry = page
                .get("results")
                .and_then(Value::as_array)
                .and_then(|rows| rows.iter().find(|r| r.get("id") == Some(&json!(4))))
                .ok_or_else(|| anyhow::anyhow!("missing own request"))?;
            assert_eq!(entry.pointer("/versions/0/requestId"), Some(&json!(4)));
            assert_eq!(
                entry.pointer("/versions/1/requestId"),
                full.then(|| json!(5)).as_ref()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn an_entry_names_its_versions() -> anyhow::Result<()> {
        let (_scratch, kit) = list_kit("request-versions").await?;
        let call = (axum::http::Method::GET, "/api/v1/request");
        let (_, answer) = kit.call(list, call, Some(ADMIN), None).await?;
        let entry = |id: i64| {
            answer
                .get("results")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .find(|r| r.get("id") == Some(&json!(id)))
                .cloned()
                .unwrap_or_default()
        };
        assert_eq!(
            entry(1).get("versions"),
            Some(&json!([
                {"requestId": 1, "serviceId": null, "status": 5, "mediaStatus": 5},
                {"requestId": 2, "serviceId": 1, "status": 2, "mediaStatus": 3}
            ])),
            "each with its own status"
        );
        let mut series = entry(4).get("versions").cloned().unwrap_or_default();
        let seasons: Vec<Vec<(Option<i64>, Option<i64>)>> = series
            .as_array_mut()
            .into_iter()
            .flatten()
            .filter_map(|version| version.as_object_mut()?.shift_remove("seasons"))
            .map(|seasons| {
                let int = |season: &Value, key: &str| season.get(key).and_then(Value::as_i64);
                let seasons = seasons.as_array().into_iter().flatten();
                seasons
                    .map(|season| (int(season, "seasonNumber"), int(season, "status")))
                    .collect()
            })
            .collect();
        assert_eq!(
            seasons,
            [
                vec![(Some(3), Some(1))],
                vec![(Some(1), Some(1)), (Some(3), Some(1))]
            ],
            "a series version with the seasons it was asked for"
        );
        assert_eq!(
            series,
            json!([
                {"requestId": 4, "serviceId": null, "status": 1, "mediaStatus": 3},
                {"requestId": 5, "serviceId": 1, "status": 1, "mediaStatus": 1}
            ]),
            "nothing recorded on the server is unknown"
        );
        assert_eq!(entry(1).get("requestGroup"), Some(&json!("a")), "a group");
        for id in [3, 6] {
            let alone = entry(id);
            assert!(
                alone.get("versions").is_none() && alone.get("requestGroup").is_none(),
                "request {id} was made alone: {alone}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn counts_match_the_entries_of_each_filter() -> anyhow::Result<()> {
        let (scratch, kit) = list_kit("request-counts").await?;
        let call = (axum::http::Method::GET, "/api/v1/request/count");
        let (_, counts) = kit.call(count, call, Some(ADMIN), None).await?;
        assert_eq!(
            counts,
            json!({
                "total": 4, "movie": 3, "tv": 1, "pending": 2, "approved": 1, "declined": 0,
                "processing": 1, "available": 0, "completed": 2
            }),
            "a group counts once wherever one of it does"
        );
        let users = [1, 2].map(|id| scratch.db.user_record(id));
        for user in users {
            let user = user.await?.map(|(user, _)| user.request_count);
            assert_eq!(user, Some(2), "each user's too");
        }
        assert_eq!(
            scratch.db.media_and_request_counts().await?,
            (4, 4),
            "and on the about page"
        );
        Ok(())
    }
}
