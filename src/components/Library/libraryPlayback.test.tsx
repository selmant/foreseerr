import LibraryPosterCard from '@app/components/Library/LibraryPosterCard';
import { libraryFetch } from '@app/components/Library/libraryFetch';
import {
  libraryInspectorSeason,
  libraryInspectorTarget,
} from '@app/components/Library/libraryInspectorTarget';
import {
  canResumeLibraryItem,
  libraryMediaActionRefs,
  libraryWatchMark,
} from '@app/components/Library/libraryPosterWatchMark';
import type {
  LibraryItemInspectorResponse,
  LibraryTitle,
  LibraryWatchNowResponse,
} from '@shared/interfaces/api/libraryInterfaces';
import axios from 'axios';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { IntlProvider } from 'react-intl';
import { MemoryRouter } from 'react-router';

const series: LibraryTitle = {
  mediaType: 'tv',
  title: 'Series',
  jellyfinItemId: 'series',
  jellyfinSeriesId: 'series',
  tmdbId: 100,
};

const recent: LibraryTitle = {
  ...series,
  jellyfinItemId: 'latest',
  playItemId: 'latest',
  versions: [{ jellyfinItemId: 'latest-dub' }],
  mediaUrl: '/latest',
  subtitle: 'S3E9 · Series',
  progressPercent: 25,
};

const inspector: LibraryItemInspectorResponse = {
  ...series,
  playItemId: 'next',
  versions: [{ jellyfinItemId: 'next-dub' }],
  playUrl: '/next',
  subtitle: 'Up next S2E7',
  seasons: [0, 1, 2, 3].map((indexNumber) => ({
    indexNumber,
    jellyfinSeasonId: 's' + indexNumber,
    name: 'Season ' + indexNumber,
  })),
};

describe('Library inspector', () => {
  it('plays the selected recently added episode even if a different one is up next', () => {
    const target = libraryInspectorTarget(recent, inspector);
    assert.equal(target.playItemId, 'latest');
    assert.equal(target.playUrl, '/latest');
    assert.deepEqual(target.versions, recent.versions);
    assert.equal(target.progressPercent, 25);
    assert.equal(
      libraryInspectorSeason(recent, inspector, null)?.indexNumber,
      3
    );
    assert.equal(
      libraryInspectorSeason(recent, inspector, 's1')?.indexNumber,
      1
    );
    const refreshed = libraryInspectorTarget(recent, inspector, [
      { jellyfinItemId: 'latest', watched: true, name: 'Episode' },
    ]);
    assert.equal(refreshed.progressPercent, 0);
  });

  it('opens the next episode season and avoids treating series progress as episode progress', () => {
    const target = libraryInspectorTarget(
      { ...series, progressPercent: 55 },
      inspector
    );
    assert.equal(target.playItemId, 'next');
    assert.deepEqual(target.versions, inspector.versions);
    assert.equal(target.progressPercent, 0);
    assert.equal(
      libraryInspectorSeason(series, inspector, 'old-season')?.indexNumber,
      2
    );
    assert.equal(
      libraryInspectorSeason(
        series,
        { ...inspector, subtitle: 'Rewatch S1E1' },
        null
      )?.indexNumber,
      1
    );
    assert.equal(
      libraryInspectorSeason(
        series,
        { ...inspector, subtitle: undefined },
        null
      )?.indexNumber,
      1
    );
  });
});

describe('Jellyfin Library watch marks', () => {
  it('honors a partially played first episode before anything is marked watched', () => {
    const started = {
      ...series,
      availableEpisodeCount: 7,
      unplayedItemCount: 7,
      inProgress: true,
    };
    assert.equal(libraryWatchMark(started), 'progress');
    assert.equal(
      libraryWatchMark({ ...started, unplayedItemCount: 3 }),
      'partial'
    );
    assert.equal(
      libraryWatchMark({ ...started, unplayedItemCount: 0 }),
      'watched'
    );
    assert.equal(
      libraryWatchMark({ ...started, availableEpisodeCount: 0 }),
      'unavailable'
    );
  });

  it('keeps episode and movie watched states independent from tracking providers', () => {
    const movies = Array.from({ length: 120 }, (_, i) => ({
      mediaType: 'movie' as const,
      tmdbId: i + 1,
      watched: false,
    }));
    assert.deepEqual(libraryMediaActionRefs([...movies, recent, series]), []);
    assert.equal(
      libraryMediaActionRefs([{ mediaType: 'movie', tmdbId: 32 }]).length,
      1
    );
    assert.equal(libraryWatchMark({ ...recent, watched: true }), 'watched');
  });

  it('resumes from ticks even before one percent has played', () => {
    assert.equal(
      canResumeLibraryItem({ progressPercent: 0, startPositionTicks: 10 }),
      true
    );
    assert.equal(
      canResumeLibraryItem({ watched: true, progressPercent: 50 }),
      false
    );
    assert.equal(canResumeLibraryItem({ progressPercent: 100 }), false);
  });

  it('does not show a play control for a show with no available episodes', () => {
    const html = renderToStaticMarkup(
      <MemoryRouter>
        <IntlProvider locale="en">
          <LibraryPosterCard item={{ ...series, availableEpisodeCount: 0 }} />
        </IntlProvider>
      </MemoryRouter>
    );
    assert.match(html, /No episodes available/);
    assert.doesNotMatch(html, /library-overview-play/);
  });
});

describe('Library refresh', () => {
  it('retains SWR data on outages but accepts partial shelves or a changed account', async () => {
    const previous = axios.defaults.adapter;
    const request = async (data: LibraryWatchNowResponse) => {
      axios.defaults.adapter = async (config) => ({
        config,
        data,
        status: 200,
        statusText: 'OK',
        headers: {},
      });
      return libraryFetch<LibraryWatchNowResponse>('/api/v1/library/watch-now');
    };
    try {
      await assert.rejects(
        request({ shelves: [], code: 'server_unreachable' }),
        /unreachable/
      );
      const partial: LibraryWatchNowResponse = {
        shelves: [{ id: 'recent', title: 'Recently Added', items: [series] }],
        code: 'server_unreachable',
      };
      assert.deepEqual(await request(partial), partial);
      assert.equal(
        (await request({ shelves: [], code: 'not_linked' })).code,
        'not_linked'
      );
    } finally {
      axios.defaults.adapter = previous;
    }
  });
});
