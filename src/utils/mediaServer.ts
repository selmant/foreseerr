import { MediaServerType, ServerType } from '@shared/constants/server';

/**
 * The display name of a media server type. Jellyfin is the fallback, as the
 * name of the Jellyfin-family code paths an unconfigured server lands on.
 */
export const mediaServerName = (type: MediaServerType | undefined): string => {
  switch (type) {
    case MediaServerType.PLEX:
      return 'Plex';
    case MediaServerType.EMBY:
      return ServerType.EMBY;
    case MediaServerType.SILO:
      return ServerType.SILO;
    default:
      return ServerType.JELLYFIN;
  }
};

/**
 * Whether the Foreseerr app's player can play the media server's items:
 * Jellyfin, and Silo (whose content ids sit where Jellyfin's item ids do).
 */
export const playsInApp = (type: MediaServerType | undefined): boolean =>
  type === MediaServerType.JELLYFIN || type === MediaServerType.SILO;
