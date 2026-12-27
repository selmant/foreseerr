import LibraryEpisodeList from '@app/components/Library/LibraryEpisodeList';
import LibraryPosterCard from '@app/components/Library/LibraryPosterCard';
import LibraryResumeCard from '@app/components/Library/LibraryResumeCard';
import Season from '@app/components/TvDetails/Season';
import type {
  LibraryEpisode,
  LibraryTitle,
  LibraryVersion,
} from '@shared/interfaces/api/libraryInterfaces';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { IntlProvider } from 'react-intl';
import { MemoryRouter } from 'react-router';
import { SWRConfig } from 'swr';

const url = (id: string) => `http://jf/web/#!/details?id=${id}`;

/** The dub first, as for a user who plays it first. */
const versions: LibraryVersion[] = [
  { jellyfinItemId: 'dub', name: 'Türkçe Dublaj', mediaUrl: url('dub') },
  { jellyfinItemId: 'film', mediaUrl: url('film') },
];

const film: LibraryTitle = {
  mediaType: 'movie',
  jellyfinItemId: 'film',
  playItemId: 'film',
  title: 'Film',
  mediaUrl: url('film'),
};

const episode: LibraryEpisode = {
  jellyfinItemId: 'film',
  name: 'Pilot',
  indexNumber: 1,
  parentIndexNumber: 1,
  mediaUrl: url('film'),
};

const inApp = (
  children: React.ReactNode,
  fallback: Record<string, unknown> = {}
) => (
  <SWRConfig
    value={{
      provider: () => new Map(),
      fallback: { '/api/v1/auth/me': { id: 1, permissions: 2 }, ...fallback },
      fetcher: async () => undefined,
    }}
  >
    <IntlProvider locale="en" onError={() => undefined}>
      <MemoryRouter>{children}</MemoryRouter>
    </IntlProvider>
  </SWRConfig>
);

const season = (item: LibraryEpisode) => ({
  '/api/v1/tv/7/season/1': {
    episodes: [{ id: 11, episodeNumber: 1, name: 'Pilot' }],
  },
  '/api/v1/library/items/show': {
    jellyfinItemId: 'show',
    seasons: [{ jellyfinSeasonId: 's1', name: 'Season 1', indexNumber: 1 }],
  },
  '/api/v1/library/series/show/seasons/s1/episodes': { episodes: [item] },
});

const surfaces: [string, (versions?: LibraryVersion[]) => string][] = [
  [
    'Continue Watching',
    (versions) =>
      renderToStaticMarkup(
        inApp(<LibraryResumeCard item={{ ...film, versions }} />)
      ),
  ],
  [
    'a poster',
    (versions) =>
      renderToStaticMarkup(
        inApp(
          <LibraryPosterCard item={{ ...film, versions }} surface="overview" />
        )
      ),
  ],
  [
    'an episode in the library',
    (versions) =>
      renderToStaticMarkup(
        inApp(
          <LibraryEpisodeList
            episodes={[{ ...episode, versions }]}
            episodesKey="episodes"
            onPlay={() => undefined}
          />
        )
      ),
  ],
  [
    'an episode on its title page',
    (versions) =>
      renderToStaticMarkup(
        inApp(
          <Season tvId={7} seasonNumber={1} jellyfinSeriesId="show" />,
          season({ ...episode, versions })
        )
      ),
  ],
];

const links = (markup: string) =>
  [...markup.matchAll(/href="([^"]*details[^"]*)"/g)].map(([, href]) => href);

describe('Play buttons of titles with several versions', () => {
  for (const [name, render] of surfaces) {
    it(`start the first version and offer the others: ${name}`, () => {
      const markup = render(versions);
      assert.deepEqual(links(markup), [url('dub')]);
      assert.ok(markup.includes('Choose a version of'));
    });

    it(`stay as they are with one version: ${name}`, () => {
      const markup = render();
      assert.deepEqual(links(markup), [url('film')]);
      assert.equal(markup.includes('Choose a version of'), false);
      assert.equal(markup.includes('aria-haspopup="menu"'), false);
    });
  }

  it('keeps Quick Request available alongside a named-only copy', () => {
    const render = (namedOnly: boolean) =>
      renderToStaticMarkup(
        inApp(
          <Season
            tvId={7}
            seasonNumber={1}
            jellyfinSeriesId="show"
            episodeRequestsEnabled
          />,
          season({ ...episode, namedOnly })
        )
      );
    const named = render(true);
    assert.deepEqual(links(named), [url('film')]);
    assert.ok(named.includes('episode-quick-request-11'));
    assert.ok(!render(false).includes('episode-quick-request-11'));
  });

  it('mark the next episode by any of its versions', () => {
    const render = (playItemId: string) =>
      renderToStaticMarkup(
        inApp(
          <LibraryEpisodeList
            episodes={[{ ...episode, versions }]}
            episodesKey="episodes"
            playItemId={playItemId}
            onPlay={() => undefined}
          />
        )
      );
    assert.ok(render('film').includes('Up next'));
    assert.ok(render('dub').includes('Up next'));
    assert.equal(render('other').includes('Up next'), false);
  });
});
