import { MediaStatus } from '@shared/constants/media';
import type Media from '@shared/entity/Media';
import type { MediaServiceStatus } from '@shared/entity/Media';
import type { DownloadingItem } from '@shared/lib/downloadtracker';

type RequestDownloadScope =
  | { type: 'movie' }
  | {
      type: 'tv';
      seasons: { seasonNumber: number }[];
      episodes: { seasonNumber: number; episodeNumber: number }[];
    };

export const getRequestDownloadStatus = (
  downloadStatus: DownloadingItem[] | undefined,
  request: RequestDownloadScope
): DownloadingItem[] => {
  const items = downloadStatus ?? [];
  if (request.type === 'movie') {
    return items;
  }

  const seasons = new Set(request.seasons.map((season) => season.seasonNumber));
  const episodes = new Set(
    request.episodes.map(
      (episode) => `${episode.seasonNumber}:${episode.episodeNumber}`
    )
  );

  return items.filter(
    (item) =>
      item.episode &&
      (seasons.has(item.episode.seasonNumber) ||
        episodes.has(
          `${item.episode.seasonNumber}:${item.episode.episodeNumber}`
        ))
  );
};

export const refreshIntervalHelper = (
  downloadItem: {
    downloadStatus: DownloadingItem[] | undefined;
    downloadStatus4k: DownloadingItem[] | undefined;
    serviceStatuses?: MediaServiceStatus[];
  },
  timer: number
) => {
  if (
    (downloadItem.downloadStatus ?? []).length > 0 ||
    (downloadItem.downloadStatus4k ?? []).length > 0 ||
    (downloadItem.serviceStatuses ?? []).some(
      (service) => (service.downloadStatus ?? []).length > 0
    )
  ) {
    return timer;
  } else {
    return 0;
  }
};

/**
 * The details pages' polling: on while something downloads, and after a
 * download was seen, on until the title stops processing. The queue empties
 * before the media turns available, and briefly on every sync reset.
 */
export const mediaRefreshInterval = (
  media: Media | undefined,
  sawDownload: { current: boolean },
  timer: number
) => {
  if (
    refreshIntervalHelper(
      {
        downloadStatus: media?.downloadStatus,
        downloadStatus4k: media?.downloadStatus4k,
        serviceStatuses: media?.serviceStatuses,
      },
      timer
    )
  ) {
    sawDownload.current = true;
    return timer;
  }

  const processing =
    [media, ...(media?.seasons ?? [])].some(
      (item) =>
        item?.status === MediaStatus.PROCESSING ||
        item?.status4k === MediaStatus.PROCESSING
    ) ||
    (media?.serviceStatuses ?? []).some((service) =>
      [service.status, ...Object.values(service.seasonStatuses ?? {})].includes(
        MediaStatus.PROCESSING
      )
    );

  return sawDownload.current && processing ? timer : 0;
};
