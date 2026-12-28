import { MediaStatus, MediaType } from '@shared/constants/media';
import type Media from '@shared/entity/Media';
import type { DownloadingItem } from '@shared/lib/downloadtracker';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  getRequestDownloadStatus,
  mediaRefreshInterval,
  refreshIntervalHelper,
} from './refreshIntervalHelper';

const download = (
  id: string,
  seasonNumber?: number,
  episodeNumber?: number
): DownloadingItem => ({
  mediaType: MediaType.TV,
  externalId: 1,
  size: 1000,
  sizeLeft: 500,
  status: 'downloading',
  timeLeft: '00:05:00',
  estimatedCompletionTime: new Date('2026-01-01T00:00:00Z'),
  title: 'Test Show',
  downloadId: id,
  ...(seasonNumber !== undefined && episodeNumber !== undefined
    ? {
        episode: {
          id: 1,
          seasonNumber,
          episodeNumber,
          absoluteEpisodeNumber: episodeNumber,
        },
      }
    : {}),
});

describe('getRequestDownloadStatus', () => {
  const s1e1 = download('s1e1', 1, 1);
  const s1e2 = download('s1e2', 1, 2);
  const s2e1 = download('s2e1', 2, 1);
  const noEpisode = download('unknown');

  it('movies retain all downloads and undefined status is empty', () => {
    assert.deepEqual(getRequestDownloadStatus([noEpisode], { type: 'movie' }), [
      noEpisode,
    ]);
    assert.deepEqual(
      getRequestDownloadStatus(undefined, { type: 'movie' }),
      []
    );
  });

  it('full season requests show only episodes from requested seasons', () => {
    assert.deepEqual(
      getRequestDownloadStatus([s1e1, s2e1, noEpisode], {
        type: 'tv',
        seasons: [{ seasonNumber: 2 }],
        episodes: [],
      }),
      [s2e1]
    );
  });

  it('episode requests show exact requested episodes', () => {
    assert.deepEqual(
      getRequestDownloadStatus([s1e1, s1e2, s2e1, noEpisode], {
        type: 'tv',
        seasons: [],
        episodes: [{ seasonNumber: 1, episodeNumber: 2 }],
      }),
      [s1e2]
    );
  });

  it('empty TV selections show no unrelated download', () => {
    assert.deepEqual(
      getRequestDownloadStatus([s1e1, noEpisode], {
        type: 'tv',
        seasons: [],
        episodes: [],
      }),
      []
    );
  });
});

const createMedia = (overrides: Partial<Media> = {}): Media =>
  ({
    id: 1,
    status: MediaStatus.UNKNOWN,
    status4k: MediaStatus.UNKNOWN,
    seasons: [],
    downloadStatus: [],
    downloadStatus4k: [],
    ...overrides,
  }) as unknown as Media;

describe('refreshIntervalHelper', () => {
  const idle = { downloadStatus: [], downloadStatus4k: undefined };

  it('polls while only a labelled server downloads', () => {
    assert.equal(
      refreshIntervalHelper(
        {
          ...idle,
          serviceStatuses: [
            {
              serviceId: 1,
              status: MediaStatus.PROCESSING,
              downloadStatus: [download('dub')],
            },
          ],
        },
        15000
      ),
      15000
    );
  });

  it('does not poll without downloads', () => {
    assert.equal(refreshIntervalHelper(idle, 15000), 0);
    assert.equal(
      refreshIntervalHelper(
        {
          ...idle,
          serviceStatuses: [{ serviceId: 1, status: MediaStatus.PROCESSING }],
        },
        15000
      ),
      0
    );
  });
});

describe('mediaRefreshInterval', () => {
  it('keeps polling until a labelled server finishes', () => {
    const sawDownload = { current: false };
    const media = (serviceStatuses: Media['serviceStatuses']) =>
      createMedia({ status: MediaStatus.AVAILABLE, serviceStatuses });

    for (const [entry, interval] of [
      [{ status: MediaStatus.PROCESSING }, 0],
      [
        { status: MediaStatus.PROCESSING, downloadStatus: [download('dub')] },
        15000,
      ],
      [{ status: MediaStatus.PROCESSING, downloadStatus: [] }, 15000],
      [
        {
          status: MediaStatus.PARTIALLY_AVAILABLE,
          seasonStatuses: { 1: MediaStatus.PROCESSING },
        },
        15000,
      ],
      [{ status: MediaStatus.AVAILABLE, seasonStatuses: null }, 0],
    ] as const) {
      assert.equal(
        mediaRefreshInterval(
          media([
            {
              serviceId: 1,
              ...entry,
            } as NonNullable<Media['serviceStatuses']>[number],
          ]),
          sawDownload,
          15000
        ),
        interval
      );
    }
  });

  it('keeps polling while the media is processing after its download leaves the queue', () => {
    const sawDownload = { current: false };

    mediaRefreshInterval(
      createMedia({
        status: MediaStatus.PROCESSING,
        downloadStatus: [download('movie-1')],
      }),
      sawDownload,
      15000
    );

    assert.equal(
      mediaRefreshInterval(
        createMedia({ status: MediaStatus.PROCESSING }),
        sawDownload,
        15000
      ),
      15000
    );
  });

  it('does not poll processing media when no download was seen', () => {
    assert.equal(
      mediaRefreshInterval(
        createMedia({ status: MediaStatus.PROCESSING }),
        { current: false },
        15000
      ),
      0
    );
  });

  it('stops polling once the media is available', () => {
    assert.equal(
      mediaRefreshInterval(
        createMedia({ status: MediaStatus.AVAILABLE }),
        { current: true },
        15000
      ),
      0
    );
  });

  it('keeps polling while a season is processing on a partially available show', () => {
    assert.equal(
      mediaRefreshInterval(
        createMedia({
          status: MediaStatus.PARTIALLY_AVAILABLE,
          seasons: [
            { seasonNumber: 1, status: MediaStatus.AVAILABLE },
            { seasonNumber: 2, status: MediaStatus.PROCESSING },
          ] as Media['seasons'],
        }),
        { current: true },
        15000
      ),
      15000
    );
  });

  it('keeps polling while a 4K season is processing', () => {
    assert.equal(
      mediaRefreshInterval(
        createMedia({
          status: MediaStatus.AVAILABLE,
          status4k: MediaStatus.PARTIALLY_AVAILABLE,
          seasons: [
            {
              seasonNumber: 1,
              status: MediaStatus.AVAILABLE,
              status4k: MediaStatus.PROCESSING,
            },
          ] as Media['seasons'],
        }),
        { current: true },
        15000
      ),
      15000
    );
  });
});
