import { MediaRequestStatus, MediaStatus } from '@shared/constants/media';
import type Media from '@shared/entity/Media';
import type { MediaServiceStatus } from '@shared/entity/Media';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import type { NonFunctionProperties } from '@shared/interfaces/api/common';
import type {
  RequestTarget,
  RequestVersion,
} from '@shared/interfaces/api/requestInterfaces';
import type { ServiceCommonServer } from '@shared/interfaces/api/serviceInterfaces';
import type { DownloadingItem } from '@shared/lib/downloadtracker';
import { isSeasonCoveredForFullRequest } from '@shared/lib/seasonRequests';

/**
 * A title has one copy per slot: standard, 4K, and one for each labelled
 * server. `serverId` names a labelled server; without it, `is4k` decides.
 */

/** A copy's status; `failed` when its request could not be sent. */
export type SlotStatus = MediaStatus | 'failed';

/** A request's status; `completed` when nothing is stored for its copy. */
export type RequestedStatus = SlotStatus | 'completed';

type SlotMedia = Partial<
  Pick<Media, 'status' | 'requests' | 'seasons' | 'serviceStatuses'>
>;

type TargetLists = Record<'movie' | 'tv', RequestTarget[] | null>;

/** Omit untouched lists so another manager's changes survive this save. */
export const changedTargets = (before: TargetLists, after: TargetLists) => {
  const changes: Partial<TargetLists> = {};
  for (const kind of ['movie', 'tv'] as const) {
    if (JSON.stringify(before[kind]) !== JSON.stringify(after[kind])) {
      changes[kind] = after[kind];
    }
  }
  return Object.keys(changes).length ? changes : undefined;
};

/** Where requests go without a labelled server, or until an admin says so. */
export const STANDARD_ONLY: RequestTarget[] = ['standard'];

export const targetServer = (target: RequestTarget): number | undefined =>
  target === 'standard' ? undefined : target;

/** The version a request is for; a 4K request counts as standard. */
export const requestTarget = (
  request: Pick<MediaRequest, 'isServiceRequest' | 'serverId'>
): RequestTarget => (request.isServiceRequest ? request.serverId : 'standard');

export type LabelledServer = ServiceCommonServer & { buttonLabel: string };

export const isLabelledServer = (
  server: ServiceCommonServer
): server is LabelledServer => !!server.buttonLabel?.trim();

export const matchesSlot = (
  request: Pick<MediaRequest, 'is4k' | 'isServiceRequest' | 'serverId'>,
  is4k: boolean,
  serverId?: number
): boolean =>
  serverId !== undefined
    ? !!request.isServiceRequest && request.serverId === serverId
    : !request.isServiceRequest && request.is4k === is4k;

/** A failed request stays open: it can be retried and blocks a new one. */
export const isOpenRequest = (request: Pick<MediaRequest, 'status'>): boolean =>
  request.status !== MediaRequestStatus.DECLINED &&
  request.status !== MediaRequestStatus.COMPLETED;

const serviceEntry = (
  media: SlotMedia | undefined,
  serverId: number
): MediaServiceStatus | undefined =>
  media?.serviceStatuses?.find((entry) => entry.serviceId === serverId);

/** The stored status of one season in a slot, without looking at requests. */
export const slotSeasonStatus = (
  media: SlotMedia | undefined,
  seasonNumber: number,
  is4k: boolean,
  serverId?: number
): MediaStatus =>
  (serverId !== undefined
    ? serviceEntry(media, serverId)?.seasonStatuses?.[seasonNumber]
    : media?.seasons?.find((season) => season.seasonNumber === seasonNumber)?.[
        is4k ? 'status4k' : 'status'
      ]) ?? MediaStatus.UNKNOWN;

/**
 * What a version of a title, or of one season, should show. Only the status
 * of the whole standard version follows its requests by itself; elsewhere a
 * request that was not sent yet leaves no trace, so open requests fill in.
 */
export const slotStatus = (
  media: SlotMedia | undefined,
  target: RequestTarget,
  seasonNumber?: number
): SlotStatus => {
  const serverId = targetServer(target);
  if (serverId === undefined && seasonNumber === undefined) {
    return media?.status ?? MediaStatus.UNKNOWN;
  }
  const stored =
    seasonNumber !== undefined
      ? slotSeasonStatus(media, seasonNumber, false, serverId)
      : ((serverId !== undefined
          ? serviceEntry(media, serverId)?.status
          : undefined) ?? MediaStatus.UNKNOWN);
  if (
    stored === MediaStatus.AVAILABLE ||
    stored === MediaStatus.PARTIALLY_AVAILABLE
  ) {
    return stored;
  }

  const statuses = (media?.requests ?? []).flatMap((request) => {
    if (!matchesSlot(request, false, serverId) || !isOpenRequest(request))
      return [];
    if (seasonNumber === undefined) return [request.status];
    return (request.seasons ?? [])
      .filter((s) => s.seasonNumber === seasonNumber)
      .map((s) => s.status);
  });
  const has = (status: MediaRequestStatus) => statuses.includes(status);

  if (has(MediaRequestStatus.APPROVED)) {
    return MediaStatus.PROCESSING;
  }
  // Approval marks the copy as processing before it is sent, so a failure
  // outranks a stored PROCESSING.
  if (has(MediaRequestStatus.FAILED)) {
    return 'failed';
  }
  if (stored === MediaStatus.PROCESSING) {
    return stored;
  }
  return has(MediaRequestStatus.PENDING) ? MediaStatus.PENDING : stored;
};

export const slotDownloads = (
  media: SlotMedia | undefined,
  serverId: number
): DownloadingItem[] => serviceEntry(media, serverId)?.downloadStatus ?? [];

/**
 * The seasons that cannot be requested again in a slot: those in an open
 * request, except `ignoredSeasons`, then those available or on their way.
 */
export const slotCoveredSeasons = (
  media: SlotMedia | undefined,
  is4k: boolean,
  serverId?: number,
  ignoredSeasons: number[] = []
): number[] => {
  const open = (media?.requests ?? []).filter(
    (request) => matchesSlot(request, is4k, serverId) && isOpenRequest(request)
  );
  const requested = open
    .flatMap((request) => request.seasons.map((season) => season.seasonNumber))
    .filter((seasonNumber) => !ignoredSeasons.includes(seasonNumber));
  const withEpisodeRequest = new Set(
    open.flatMap((request) =>
      (request.episodes ?? []).map((episode) => episode.seasonNumber)
    )
  );
  const known =
    serverId !== undefined
      ? Object.keys(serviceEntry(media, serverId)?.seasonStatuses ?? {}).map(
          Number
        )
      : (media?.seasons ?? []).map((season) => season.seasonNumber);

  return [
    ...requested,
    ...known.filter(
      (seasonNumber) =>
        isSeasonCoveredForFullRequest(
          slotSeasonStatus(media, seasonNumber, is4k, serverId),
          withEpisodeRequest.has(seasonNumber)
        ) && !requested.includes(seasonNumber)
    ),
  ];
};

/**
 * The seasons none of these versions needs. A request skips the versions that
 * have a season, so it stays on offer while any of them lacks it.
 */
export const coveredSeasons = (
  media: SlotMedia | undefined,
  targets: RequestTarget[],
  ignoredSeasons: number[] = []
): number[] => {
  const [first = [], ...others] = targets.map((target) =>
    slotCoveredSeasons(media, false, targetServer(target), ignoredSeasons)
  );
  return first.filter((season) =>
    others.every((covered) => covered.includes(season))
  );
};

/** Whether nobody has asked for this version of the title yet. */
export const isMissing = (
  media: SlotMedia | undefined,
  target: RequestTarget
): boolean => {
  const status = slotStatus(media, target);
  return (
    status === MediaStatus.UNKNOWN ||
    // The standard version stays deleted while its new request is pending.
    (status === MediaStatus.DELETED &&
      !(media?.requests ?? []).some(
        (request) =>
          request.status === MediaRequestStatus.PENDING &&
          matchesSlot(request, false, targetServer(target))
      ))
  );
};

/** The version whose status stands for the title: standard if it counts. */
export const mainTarget = (targets: RequestTarget[]): RequestTarget =>
  targets.includes('standard') ? 'standard' : (targets[0] ?? 'standard');

/** The title's status for someone whose requests go to `targets`. */
export const mainStatus = (
  media: SlotMedia | undefined,
  targets: RequestTarget[]
): SlotStatus | undefined =>
  !media || media.status === MediaStatus.BLOCKLISTED
    ? media?.status
    : slotStatus(media, mainTarget(targets));

/** Whether the title is there, if only in part, for the same person. */
export const isAvailable = (
  media: SlotMedia | undefined,
  targets: RequestTarget[]
): boolean => {
  const status = mainStatus(media, targets);
  return (
    status === MediaStatus.AVAILABLE ||
    status === MediaStatus.PARTIALLY_AVAILABLE
  );
};

/**
 * One entry per press of the request button: the requests of a group
 * together, standard version first and the others by server, at the place of
 * the first of them.
 */
export const groupRequests = <
  T extends Pick<
    MediaRequest,
    'requestGroup' | 'isServiceRequest' | 'serverId'
  >,
>(
  requests: T[]
): T[][] => {
  const entries: T[][] = [];
  const groups = new Map<string, T[]>();
  for (const request of requests) {
    const group = request.requestGroup
      ? groups.get(request.requestGroup)
      : undefined;
    if (group) {
      group.push(request);
      group.sort(
        (a, b) =>
          Number(!!a.isServiceRequest) - Number(!!b.isServiceRequest) ||
          a.serverId - b.serverId
      );
      continue;
    }
    const entry = [request];
    entries.push(entry);
    if (request.requestGroup) {
      groups.set(request.requestGroup, entry);
    }
  }
  return entries;
};

/**
 * The pending requests that change when `request` is edited: its whole group.
 * The title has them in full; `request` alone until it is loaded.
 */
export const editedRequests = <T extends NonFunctionProperties<MediaRequest>>(
  media: { requests?: T[] } | undefined,
  request: T
): T[] => {
  const pending = (media?.requests ?? []).filter(
    (item) =>
      item.id === request.id ||
      (!!request.requestGroup &&
        item.requestGroup === request.requestGroup &&
        item.status === MediaRequestStatus.PENDING)
  );
  return pending.length ? groupRequests(pending)[0] : [request];
};

/**
 * The requests that an entry of the request list stands for. The entry holds
 * one of them in full, and the version, id, status and seasons of the others.
 */
export const entryRequests = <T extends NonFunctionProperties<MediaRequest>>(
  request: T,
  versions?: RequestVersion[]
): T[] =>
  versions?.length
    ? versions.map(({ requestId, serviceId, status, seasons }) =>
        requestId === request.id
          ? request
          : {
              ...request,
              id: requestId,
              status,
              seasons: seasons ?? request.seasons,
              isServiceRequest: serviceId !== null,
              serverId: serviceId ?? request.serverId,
            }
      )
    : [request];

/** Every season an entry asks for: its versions can lack different ones. */
export const requestedSeasons = (
  requests: Pick<MediaRequest, 'seasons'>[]
): MediaRequest['seasons'] =>
  [
    ...new Map(
      requests
        .flatMap((request) => request.seasons ?? [])
        .map((season) => [season.seasonNumber, season])
    ).values(),
  ].sort((a, b) => a.seasonNumber - b.seasonNumber);

/** The copy a request is for, as the request lists show it. */
export const requestedCopy = (
  request: NonFunctionProperties<MediaRequest>
): {
  status: RequestedStatus;
  downloadStatus?: DownloadingItem[];
  serviceUrl?: string;
  jellyfinItemId?: string | null;
} => {
  const { media } = request;
  if (request.isServiceRequest) {
    const entry = serviceEntry(media, request.serverId);
    // Removal clears the season map. Keep the copy's terminal status
    // without masking a later pending or failed request for those seasons.
    const deleted =
      request.status === MediaRequestStatus.COMPLETED &&
      entry?.status === MediaStatus.DELETED &&
      !entry.seasonStatuses;
    // No Jellyfin id: the media server link opens the standard copy.
    return {
      // The stored statuses go when a server is removed; its completed
      // requests stay.
      status:
        !entry && request.status === MediaRequestStatus.COMPLETED
          ? 'completed'
          : deleted
            ? MediaStatus.DELETED
            : versionStatus(
                { ...media, requests: [request] },
                request.serverId,
                request.type === 'tv'
                  ? (request.seasons ?? []).map((s) => s.seasonNumber)
                  : []
              ),
      downloadStatus: slotDownloads(media, request.serverId),
      serviceUrl: entry?.serviceUrl ?? undefined,
    };
  }
  return request.is4k
    ? {
        status: media.status4k,
        downloadStatus: media.downloadStatus4k,
        serviceUrl: media.serviceUrl4k,
        jellyfinItemId: media.jellyfinMediaId4k,
      }
    : {
        status: media.status,
        downloadStatus: media.downloadStatus,
        serviceUrl: media.serviceUrl,
        jellyfinItemId: media.jellyfinMediaId,
      };
};

/** Display only. Other configured copies never become members of this request group. */
export const additionalTargets = (
  requests: Pick<MediaRequest, 'is4k' | 'serverId' | 'isServiceRequest'>[],
  targets: RequestTarget[]
) =>
  !requests.length || requests.some((r) => r.is4k) || targets.length < 2
    ? []
    : targets.filter(
        (target) => !requests.some((r) => requestTarget(r) === target)
      );

/** A later season may be available while the one in this row is still missing. */
export const versionStatus = (
  media: SlotMedia,
  target: RequestTarget,
  seasons: number[]
): SlotStatus => {
  if (!seasons.length) return slotStatus(media, target);
  const states = seasons.map((n) => slotStatus(media, target, n));
  if (states.every((s) => s === MediaStatus.AVAILABLE))
    return MediaStatus.AVAILABLE;
  if (
    states.some(
      (s) =>
        s === MediaStatus.AVAILABLE || s === MediaStatus.PARTIALLY_AVAILABLE
    )
  )
    return MediaStatus.PARTIALLY_AVAILABLE;
  if (states.includes('failed')) return 'failed';
  if (states.includes(MediaStatus.PROCESSING)) return MediaStatus.PROCESSING;
  if (states.includes(MediaStatus.PENDING)) return MediaStatus.PENDING;
  return states.every((s) => s === MediaStatus.DELETED)
    ? MediaStatus.DELETED
    : MediaStatus.UNKNOWN;
};

// A season still held by another charged version cannot be refunded and
// does not cost another unit if it is selected again.
export const retainedSeasons = (
  requests: MediaRequest[] | undefined,
  group: string | null | undefined,
  owner: number | undefined
) =>
  new Set(
    group && owner
      ? (requests ?? [])
          .filter(
            (r) =>
              r.requestGroup === group &&
              r.requestedBy?.id === owner &&
              !r.ignoreQuota &&
              r.status !== MediaRequestStatus.DECLINED &&
              r.status !== MediaRequestStatus.PENDING
          )
          .flatMap((r) => (r.seasons ?? []).map((s) => s.seasonNumber))
      : []
  );
