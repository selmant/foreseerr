import { isLibraryEpisodePoster } from '@app/components/Library/libraryPosterWatchMark';
import type {
  LibraryEpisode,
  LibraryItemInspectorResponse,
  LibraryTitle,
} from '@shared/interfaces/api/libraryInterfaces';

/** Episode shelves open a series inspector, but the selected episode keeps its own Play button. */
export const libraryInspectorTarget = (
  item?: LibraryTitle | null,
  data?: LibraryItemInspectorResponse,
  episodes?: LibraryEpisode[]
) => {
  if (item && isLibraryEpisodePoster(item)) {
    const episode = episodes?.find(
      (entry) => entry.jellyfinItemId === item.jellyfinItemId
    );
    const playback = episode ?? item;
    return {
      episode: true,
      versions: episode?.versions ?? item.versions,
      playItemId: item.jellyfinItemId,
      playUrl: episode?.mediaUrl ?? item.mediaUrl,
      subtitle: episode?.subtitle ?? item.subtitle,
      progressPercent: playback.watched ? 0 : (playback.progressPercent ?? 0),
      startPositionTicks: playback.watched ? 0 : playback.startPositionTicks,
    };
  }

  return {
    episode: false,
    versions: data?.versions,
    playItemId: data?.playItemId,
    playUrl: data?.playUrl ?? data?.mediaUrl,
    subtitle: data?.subtitle,
    // A browse row can contain aggregate series progress. Only show the
    // selected playback target's progress once its inspector has loaded.
    progressPercent:
      data?.mediaType === 'movie' && data.watched
        ? 0
        : (data?.progressPercent ?? 0),
    startPositionTicks:
      data?.mediaType === 'movie' && data.watched
        ? 0
        : data?.startPositionTicks,
  };
};

/** Prefer a user selection, then the season containing the selected or next episode. */
export const libraryInspectorSeason = (
  item: LibraryTitle | null,
  data: LibraryItemInspectorResponse | undefined,
  selected: string | null
) => {
  const seasons = data?.seasons;
  if (!seasons?.length) return undefined;
  const subtitle =
    item && isLibraryEpisodePoster(item) ? item.subtitle : data?.subtitle;
  const code = subtitle?.match(/^(?:Up next |Rewatch )?S(\d+)E\d+\b/);
  return (
    seasons.find((season) => season.jellyfinSeasonId === selected) ??
    (code &&
      seasons.find((season) => season.indexNumber === Number(code[1]))) ??
    seasons.find((season) => (season.indexNumber ?? 0) >= 1) ??
    seasons[0]
  );
};
