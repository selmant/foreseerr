import SearchInput from '@app/components/Layout/SearchInput';
import LibraryBrowse from '@app/components/Library/LibraryBrowse';
import Search from '@app/components/Search';
import { Window, type HTMLElement as HappyElement } from 'happy-dom';
import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { act } from 'react';
import { HelmetProvider } from 'react-helmet-async';
import { IntlProvider } from 'react-intl';
import { Outlet, RouterProvider, createMemoryRouter } from 'react-router';
import { SWRConfig } from 'swr';

let cleanup: () => Promise<void>;

const mountSearch = async (
  path: string,
  {
    loader,
    libraryResponse,
  }: {
    loader?: () => Promise<null>;
    libraryResponse?: Promise<unknown>;
  } = {}
) => {
  const window = new Window({ url: 'http://localhost/' });
  const document = window.document;
  const globals = {
    window,
    document,
    IS_REACT_ACT_ENVIRONMENT: true,
    requestAnimationFrame: window.requestAnimationFrame.bind(window),
    cancelAnimationFrame: window.cancelAnimationFrame.bind(window),
  };
  const previous = Object.getOwnPropertyDescriptors(globalThis);
  Object.assign(globalThis, globals);
  const { createRoot } = await import('react-dom/client');
  const root = createRoot(document.body as unknown as HTMLElement);
  const router = createMemoryRouter(
    [
      {
        path: '/',
        element: (
          <>
            <SearchInput />
            <main tabIndex={-1}>
              <Outlet />
            </main>
          </>
        ),
        children: [
          { index: true, element: null },
          { path: 'search', element: <Search /> },
          { path: 'library', element: null },
          { path: 'library/browse', element: <LibraryBrowse />, loader },
        ],
      },
    ],
    { initialEntries: [path] }
  );
  cleanup = async () => {
    await act(async () => root.unmount());
    router.dispose();
    await window.happyDOM.close();
    for (const key of Object.keys(globals)) {
      if (previous[key]) Object.defineProperty(globalThis, key, previous[key]);
      else Reflect.deleteProperty(globalThis, key);
    }
  };
  const requests: string[] = [];
  await act(async () => {
    root.render(
      <HelmetProvider>
        <IntlProvider locale="en">
          <SWRConfig
            value={{
              provider: () => new Map(),
              fetcher: async (key: string) => {
                requests.push(key);
                if (key.startsWith('/api/v1/search?')) {
                  const results = key.includes('query=actor')
                    ? [{ mediaType: 'person', name: 'Test Actor', id: 1 }]
                    : [];
                  return { page: 1, totalPages: 1, results };
                }
                if (
                  libraryResponse &&
                  key.startsWith('/api/v1/library/browse?')
                ) {
                  return libraryResponse;
                }
                if (key.startsWith('/api/v1/library/browse?q=empty-series&')) {
                  return {
                    results: [
                      {
                        title: 'Empty Series',
                        mediaType: 'tv',
                        jellyfinItemId: 'show',
                        jellyfinSeriesId: 'show',
                        availableEpisodeCount: 0,
                      },
                    ],
                    pageInfo: { results: 1, page: 1, pages: 1 },
                  };
                }
                return {
                  results: [],
                  pageInfo: { results: 0, page: 1, pages: 1 },
                };
              },
            }}
          >
            <RouterProvider router={router} />
          </SWRConfig>
        </IntlProvider>
      </HelmetProvider>
    );
  });

  const input = document.querySelector('input')!;
  const type = (text: string) =>
    act(async () => {
      // Bypass React's own input tracker, as a native keystroke would.
      Object.getOwnPropertyDescriptor(
        window.HTMLInputElement.prototype,
        'value'
      )!.set!.call(input, text);
      input.dispatchEvent(new window.Event('input', { bubbles: true }));
    });
  const submit = () =>
    act(async () => {
      document
        .querySelector('form')!
        .dispatchEvent(
          new window.Event('submit', { bubbles: true, cancelable: true })
        );
    });
  const click = (selector: string) =>
    act(async () => {
      const button = document.querySelector<HappyElement>(selector);
      assert.ok(button, selector);
      button.click();
    });
  const url = () =>
    router.state.location.pathname + router.state.location.search;
  return { router, input, type, submit, click, url, requests, document };
};

const settle = () =>
  act(async () => {
    await delay(350);
  });

describe('Header search', () => {
  afterEach(async () => cleanup?.());

  it('does not replay a submitted search after Back', async () => {
    const { type, submit, router, input, url } = await mountSearch('/library');
    await type('dune');
    await submit();
    assert.equal(url(), '/library/browse?q=dune');
    await act(async () => {
      await router.navigate(-1);
    });
    await settle();
    assert.equal(url(), '/library');
    assert.equal(input.value, '');
    await act(async () => {
      await router.navigate(1);
    });
    assert.equal(input.value, 'dune');
  });

  it('cancels a pending Library navigation when cleared', async () => {
    const gate = Promise.withResolvers<null>();
    const { type, submit, click, router, url, input } = await mountSearch(
      '/library',
      { loader: () => gate.promise }
    );
    await type('dune');
    await submit();
    assert.equal(router.state.navigation.state, 'loading');
    await click('[aria-label="Clear search"]');
    await act(async () => gate.resolve(null));
    await settle();
    assert.equal(url(), '/library');
    assert.equal(input.value, '');
  });

  it('keeps new edits during filter changes and clears only the query', async () => {
    const { type, submit, click, input, requests, url } = await mountSearch(
      '/library/browse?genre=Drama&genre=Comedy&sort=title'
    );
    await type('dune');
    await submit();
    await type('dune 2');
    await click('[aria-label="Media type"] button:nth-child(2)');
    await settle();
    assert.equal(input.value, 'dune 2');
    assert.equal(
      url(),
      '/library/browse?q=dune+2&mediaType=movie&genre=Drama&genre=Comedy&sort=title'
    );
    assert.ok(
      requests.includes(
        '/api/v1/library/browse?q=dune%202&mediaType=movie&genre=Drama&genre=Comedy&sort=title&take=24&skip=0'
      )
    );
    await click('[aria-label="Clear search"]');
    assert.equal(
      url(),
      '/library/browse?mediaType=movie&genre=Drama&genre=Comedy&sort=title'
    );
  });

  it('takes a Library query to Discover without the Library filters', async () => {
    const { click, input, url, document } = await mountSearch(
      '/library/browse?q=Tom+%26+Jerry&mediaType=movie'
    );
    assert.match(
      document.body.textContent ?? '',
      /Search Discover for “Tom & Jerry”/
    );
    await click('a[href^="/search?"]');
    assert.equal(url(), '/search?query=Tom+%26+Jerry');
    assert.equal(input.value, 'Tom & Jerry');
    await click('[aria-label="Clear search"]');
    assert.equal(url(), '/library/browse?q=Tom+%26+Jerry&mediaType=movie');
  });

  it('discards an unfinished search when navigating to another scope', async () => {
    const { type, router, url, input } = await mountSearch('/');
    await type('dune');
    await act(async () => {
      await router.navigate('/library');
    });
    await settle();
    assert.equal(url(), '/library');
    assert.equal(input.value, '');
  });

  it('shows Library-only results without promising playback or claiming nothing matched', async () => {
    const { document, type, submit, url } = await mountSearch('/');
    await type('empty-series');
    await submit();
    assert.equal(url(), '/search?query=empty-series');
    const text = document.body.textContent ?? '';
    assert.match(text, /In Your Library/);
    assert.match(text, /1 matching title/);
    assert.match(text, /No episodes available/);
    assert.match(text, /No additional matches in Discover/);
    assert.doesNotMatch(text, /Nothing found|0 results loaded|watch now/);
    assert.equal(
      document.querySelector('[data-testid="library-overview-play"]'),
      null
    );
    assert.equal(
      document
        .querySelector('a[href^="/library/browse"]')
        ?.getAttribute('href'),
      '/library/browse?q=empty-series&sort=title&order=asc'
    );
  });

  it('keeps Discover usable when Jellyfin is slow or unavailable', async () => {
    const library = Promise.withResolvers<unknown>();
    const { document } = await mountSearch('/search?query=actor', {
      libraryResponse: library.promise,
    });
    assert.match(document.body.textContent ?? '', /Test Actor/);
    await act(async () =>
      library.resolve({
        code: 'server_unreachable',
        pageInfo: { results: 0 },
        results: [],
      })
    );
    assert.match(document.body.textContent ?? '', /Test Actor/);
    assert.equal(document.querySelector('#search-library-results'), null);
  });

  it('shows the empty state only when both sources have no matches', async () => {
    const library = Promise.withResolvers<unknown>();
    const { document } = await mountSearch('/search?query=unknown', {
      libraryResponse: library.promise,
    });
    assert.match(document.body.textContent ?? '', /Searching…/);
    assert.doesNotMatch(document.body.textContent ?? '', /Nothing found/);
    await act(async () =>
      library.resolve({ pageInfo: { results: 0 }, results: [] })
    );
    assert.match(
      document.body.textContent ?? '',
      /Nothing found for “unknown”/
    );
    assert.equal(document.querySelector('#search-library-results'), null);
  });
});
