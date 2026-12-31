import type { MediaStatus } from '@shared/constants/media';
import type { PaginatedResponse } from './common';

export type LibraryWatchedFilter = 'unwatched' | 'inProgress' | 'played';
export type LibraryBrowseSort =
  | 'dateAdded'
  | 'title'
  | 'premiereDate'
  | 'lastPlayed';
export type LibraryBrowseOrder = 'asc' | 'desc';
export type LibraryImageType = 'primary' | 'backdrop';

export interface LibraryBrowseQuery {
  q?: string;
  mediaType?: 'movie' | 'tv';
  watched?: LibraryWatchedFilter;
  genre?: string[];
  audioLanguage?: string[];
  yearFrom?: number;
  yearTo?: number;
  sort?: LibraryBrowseSort;
  order?: LibraryBrowseOrder;
  take?: number;
  skip?: number;
}

/** One version of a movie or an episode. */
export interface LibraryVersion {
  /** Version ID. Jellyfin Web may still select a partially watched copy. */
  jellyfinItemId: string;
  /** Left out for the standard version when nothing in its file names it. */
  name?: string;
  mediaUrl?: string;
}

export interface LibraryTitle {
  mediaId?: number;
  tmdbId?: number;
  mediaType: 'movie' | 'tv';
  /** Primary Jellyfin id (movie, episode, or series depending on shelf row). */
  jellyfinItemId: string;
  /** Fallback when versions is absent. For series rows this is the resolved episode ID. */
  playItemId?: string;
  /** Series id when the row is a series or an episode. Used to open the panel. */
  jellyfinSeriesId?: string;
  title: string;
  subtitle?: string;
  overview?: string;
  mediaUrl?: string;
  status?: MediaStatus;
  /** Episode/movie progress 0–100 when resume data is present. */
  progressPercent?: number;
  /** Jellyfin resume metadata for display; native protocol v1 does not send it. */
  startPositionTicks?: number;
  year?: number;
  genres?: string[];
  watched?: boolean;
  inProgress?: boolean;
  addedAt?: string;
  lastPlayedAt?: string;
  posterUrl?: string;
  backdropUrl?: string;
  runtimeMinutes?: number;
  /** Movie id, or parent series id for episode rows. */
  inspectorItemId?: string;
  /** Unplayed episodes remaining. Set on series rows from Jellyfin UserData. */
  unplayedItemCount?: number;
  /** Episodes currently present in the Jellyfin library. Set on series rows. */
  availableEpisodeCount?: number;
  /** Every version of what Play starts, the first one to play first. Left out
   * when there is only one or it isn't known. */
  versions?: LibraryVersion[];
}

export interface LibraryShelf {
  id: 'continue' | 'recent' | 'recent-episodes' | 'forgotten';
  title: string;
  items: LibraryTitle[];
}

export interface LibraryWatchNowResponse {
  shelves: LibraryShelf[];
  code?: 'not_linked' | 'server_unreachable' | 'unsupported_media_server';
}

export interface LibraryAvailableResponse extends PaginatedResponse {
  results: LibraryTitle[];
  code?: 'not_linked' | 'server_unreachable' | 'unsupported_media_server';
}

export interface LibraryBrowseResponse extends PaginatedResponse {
  results: LibraryTitle[];
  code?: 'not_linked' | 'server_unreachable' | 'unsupported_media_server';
}

export interface LibraryFacetsResponse {
  genres: string[];
  /** Languages of the soundtracks, one code for each. */
  audioLanguages?: string[];
  yearMin?: number;
  yearMax?: number;
  code?: 'not_linked' | 'server_unreachable' | 'unsupported_media_server';
}

export interface LibraryItemInspectorResponse {
  jellyfinItemId: string;
  jellyfinSeriesId?: string;
  mediaType: 'movie' | 'tv';
  title: string;
  subtitle?: string;
  overview?: string;
  year?: number;
  runtimeMinutes?: number;
  genres?: string[];
  posterUrl?: string;
  backdropUrl?: string;
  progressPercent?: number;
  watched?: boolean;
  inProgress?: boolean;
  startPositionTicks?: number;
  playItemId?: string;
  playUrl?: string;
  mediaUrl?: string;
  mediaId?: number;
  tmdbId?: number;
  status?: MediaStatus;
  seasons?: LibrarySeriesSeason[];
  /** As in LibraryTitle. */
  versions?: LibraryVersion[];
  code?:
    | 'not_linked'
    | 'server_unreachable'
    | 'unsupported_media_server'
    | 'not_found';
}

export interface LibrarySeriesSeason {
  jellyfinSeasonId: string;
  name: string;
  indexNumber?: number;
  episodeCount?: number;
}

export interface LibrarySeriesDetailResponse {
  jellyfinSeriesId: string;
  tmdbId?: number;
  title: string;
  playItemId?: string;
  /** Concrete Jellyfin episode URL for ordinary-browser Play next. */
  playUrl?: string;
  subtitle?: string;
  startPositionTicks?: number;
  seasons: LibrarySeriesSeason[];
  /** As in LibraryTitle. */
  versions?: LibraryVersion[];
  code?:
    | 'not_linked'
    | 'server_unreachable'
    | 'unsupported_media_server'
    | 'not_found';
}

export interface LibraryEpisode {
  /** All copies belong to named servers, so the standard episode can still be requested. */
  namedOnly?: boolean;
  jellyfinItemId: string;
  name: string;
  indexNumber?: number;
  parentIndexNumber?: number;
  subtitle?: string;
  overview?: string;
  progressPercent?: number;
  startPositionTicks?: number;
  /** Concrete Jellyfin episode URL for ordinary-browser playback. */
  mediaUrl?: string;
  watched?: boolean;
  /** As in LibraryTitle. */
  versions?: LibraryVersion[];
}

export interface LibrarySeasonEpisodesResponse {
  jellyfinSeriesId: string;
  jellyfinSeasonId: string;
  episodes: LibraryEpisode[];
  code?:
    | 'not_linked'
    | 'server_unreachable'
    | 'unsupported_media_server'
    | 'not_found';
}
