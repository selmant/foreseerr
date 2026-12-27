import { MediaStatus } from '@shared/constants/media';
import type {
  AiAvailability,
  AiPick,
} from '@shared/interfaces/api/aiInterfaces';
import type { PublicSettingsResponse } from '@shared/interfaces/api/settingsInterfaces';
import type { MovieResult, TvResult } from '@shared/models/Search';

const AVAILABLE = [MediaStatus.AVAILABLE, MediaStatus.PARTIALLY_AVAILABLE];

const isThere = (
  info: MovieResult['mediaInfo'],
  server: number | undefined
): boolean =>
  (server === undefined
    ? [info?.status, info?.status4k]
    : [info?.serviceStatuses?.find((s) => s.serviceId === server)?.status]
  ).some((status) => status !== undefined && AVAILABLE.includes(status));

/**
 * The picks this person may see under the server's hiding settings.
 * `availability` is the run's filter: a library-only run shows available
 * titles even when `hideAvailable` is on, since that is what was asked for.
 * `servers` names the labelled server whose version of a title counts for this
 * person, when that isn't the standard one.
 */
export const visibleAiPicks = (
  picks: AiPick[],
  settings: Pick<
    PublicSettingsResponse,
    'hideAvailable' | 'hideRequested' | 'hideBlocklisted'
  >,
  canViewBlocklist: boolean,
  availability?: AiAvailability | null,
  servers: { movie?: number; tv?: number } = {}
): AiPick[] =>
  picks.filter((pick) => {
    const info = (pick.item as unknown as MovieResult | TvResult).mediaInfo;
    if (
      info?.status === MediaStatus.BLOCKLISTED &&
      (!canViewBlocklist || settings.hideBlocklisted)
    )
      return false;
    if (
      settings.hideAvailable &&
      availability !== 'library' &&
      isThere(info, servers[pick.mediaType])
    )
      return false;
    return !(settings.hideRequested && info?.hasActiveRequest);
  });
