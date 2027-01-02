export type LibraryWatchMark =
  | 'unavailable'
  | 'unplayed'
  | 'watched'
  | 'progress'
  | 'partial';

export const isLibrarySeriesPoster = (item: {
  mediaType?: 'movie' | 'tv';
  jellyfinItemId?: string;
  jellyfinSeriesId?: string;
}): boolean =>
  item.mediaType === 'tv' &&
  Boolean(item.jellyfinSeriesId) &&
  item.jellyfinItemId === item.jellyfinSeriesId;

/** Episode row in a shelf (not the series shell). */
export const isLibraryEpisodePoster = (item: {
  mediaType?: 'movie' | 'tv';
  jellyfinItemId?: string;
  jellyfinSeriesId?: string;
}): boolean =>
  Boolean(item.jellyfinSeriesId) &&
  Boolean(item.jellyfinItemId) &&
  item.jellyfinItemId !== item.jellyfinSeriesId;

/**
 * Browse filters use Jellyfin playback state. Use external tracking only
 * when a movie has no Jellyfin state, never to override an explicit false.
 * Episodes and series share the same TMDB id and need their own progress.
 */
export const overlayTitleActionWatched = (item: {
  watched?: boolean;
  mediaType?: 'movie' | 'tv';
  jellyfinItemId?: string;
  jellyfinSeriesId?: string;
}): boolean =>
  item.watched == null &&
  item.mediaType === 'movie' &&
  !isLibraryEpisodePoster(item);

/** Jellyfin can supply a nonzero resume position before progress rounds to 1%. */
export const canResumeLibraryItem = (item: {
  watched?: boolean;
  progressPercent?: number;
  startPositionTicks?: number;
}) => {
  const percent = item.progressPercent ?? 0;
  return (
    !item.watched &&
    ((item.startPositionTicks ?? 0) > 0 || (percent > 0 && percent < 100))
  );
};

export const libraryWatchMark = (item: {
  mediaType?: 'movie' | 'tv';
  jellyfinItemId?: string;
  jellyfinSeriesId?: string;
  watched?: boolean;
  inProgress?: boolean;
  progressPercent?: number;
  startPositionTicks?: number;
  unplayedItemCount?: number;
  availableEpisodeCount?: number;
  lastPlayedAt?: string;
}): LibraryWatchMark => {
  if (isLibrarySeriesPoster(item)) {
    const available = item.availableEpisodeCount;
    const unplayed = item.unplayedItemCount;

    // A series shell can remain after its episodes are removed by another
    // application. It is not a completed series; there is simply nothing
    // currently available to play.
    if (available === 0) {
      return 'unavailable';
    }

    if (available != null && unplayed != null) {
      if (unplayed === 0) {
        return 'watched';
      }
      if (unplayed >= available) {
        return item.inProgress ? 'progress' : 'unplayed';
      }
      return 'partial';
    }

    // Older Jellyfin versions may omit aggregate counts. Do not let an
    // external show-level status turn a partially watched series into a
    // completed one in that case.
    if (item.watched) return 'watched';
    if (item.inProgress) return unplayed ? 'partial' : 'progress';
    return 'unplayed';
  }

  if (item.watched) return 'watched';
  if (item.inProgress || canResumeLibraryItem(item)) return 'progress';
  return 'unplayed';
};

export const showLibraryUnplayedPip = (
  item: Parameters<typeof libraryWatchMark>[0]
): boolean => libraryWatchMark(item) === 'unplayed';

export const libraryMediaActionRefs = (
  items: {
    mediaType: 'movie' | 'tv';
    tmdbId?: number;
    title?: string;
    year?: number;
    watched?: boolean;
    jellyfinItemId?: string;
    jellyfinSeriesId?: string;
  }[]
) =>
  items.flatMap((item) => {
    if (!item.tmdbId || !overlayTitleActionWatched(item)) return [];
    return [
      {
        mediaType: item.mediaType,
        tmdbId: item.tmdbId,
        title: item.title,
        year: item.year,
      },
    ];
  });
