import type {
  MediaRequestStatus,
  MediaStatus,
  MediaType,
} from '@shared/constants/media';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import type { NonFunctionProperties, PaginatedResponse } from './common';

/**
 * Where a request can go: `standard` is the normal copy of a title, a number
 * is the id of a labelled server, which keeps a version of its own.
 */
export type RequestTarget = 'standard' | number;

export interface RequestTargets {
  movie: RequestTarget[];
  tv: RequestTarget[];
}

/** One version of a title in a group of requests that were made together. */
export interface RequestVersion {
  requestId: number;
  /** The labelled server, or null for the standard version. */
  serviceId: number | null;
  status: MediaRequestStatus;
  mediaStatus: MediaStatus;
  /** Series: the seasons this version was asked for. */
  seasons?: MediaRequest['seasons'];
}

export type EpisodeSelection =
  | { type: 'single'; episodeTvdbId: number }
  | {
      type: 'range';
      startEpisodeTvdbId: number;
      endEpisodeTvdbId: number;
    }
  | { type: 'after'; startEpisodeTvdbId: number }
  | { type: 'watchAhead'; count: number };

export interface RequestResultsResponse extends PaginatedResponse {
  results: (NonFunctionProperties<MediaRequest> & {
    profileName?: string;
    canRemove?: boolean;
    /** Only on an entry that stands for a group of requests. */
    versions?: RequestVersion[];
  })[];
  serviceErrors: {
    radarr: { id: number; name: string }[];
    sonarr: { id: number; name: string }[];
  };
}

export type MediaRequestBody = {
  mediaType: MediaType;
  mediaId: number;
  tvdbId?: number;
  seasons?: number[] | 'all';
  episodeSelection?: EpisodeSelection;
  is4k?: boolean;
  /** Request from the labelled server `serverId`. */
  isServiceRequest?: boolean;
  serverId?: number;
  profileId?: number;
  profileName?: string;
  rootFolder?: string;
  languageProfileId?: number;
  metadataLanguageId?: number | null;
  userId?: number;
  tags?: number[];
  ignoreQuota?: boolean;
};
