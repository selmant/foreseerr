import Blocklist from '@app/components/Blocklist';
import Discover from '@app/components/Discover';
import CreateSlider from '@app/components/Discover/CreateSlider';
import DiscoverMovieKeyword from '@app/components/Discover/DiscoverMovieKeyword';
import DiscoverTvKeyword from '@app/components/Discover/DiscoverTvKeyword';
import FilterSlideover from '@app/components/Discover/FilterSlideover';
import { UserSelector } from '@app/components/Selector';
import {
  loadCompanyOptions,
  loadKeywordOptions,
} from '@app/components/Selector/tmdbSearchOptions';
import SettingsLogs from '@app/components/Settings/SettingsLogs';
import UserList from '@app/components/UserList';
import { SettingsProvider } from '@app/context/SettingsContext';
import { encodeURIExtraParams } from '@app/hooks/useDiscover';
import { DiscoverSliderType } from '@shared/constants/discover';
import type { PublicSettingsResponse } from '@shared/interfaces/api/settingsInterfaces';
import axios from 'axios';
import { Window } from 'happy-dom';
import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import type { ReactNode } from 'react';
import { act } from 'react';
import { HelmetProvider } from 'react-helmet-async';
import { IntlProvider } from 'react-intl';
import { MemoryRouter, useLocation } from 'react-router';
import { SWRConfig } from 'swr';

const TEXT = `Fast & Furious: [Ocean's] 1+1 (a/b)!`;

const settings = {
  traktConfigured: true,
  mdblistConfigured: true,
} as PublicSettingsResponse;

let cleanup: (() => Promise<void>) | undefined;
const adapter = axios.defaults.adapter;

afterEach(async () => {
  await cleanup?.();
  cleanup = undefined;
  axios.defaults.adapter = adapter;
});

/** Answer axios calls with an empty list and collect their URLs. */
const captureAxios = (requests: string[]) => {
  axios.defaults.adapter = async (config) => {
    requests.push(axios.getUri(config));
    return {
      data: { results: [] },
      status: 200,
      statusText: 'OK',
      headers: {},
      config,
    };
  };
};

/** The value of `key` in a request to `path`, which the API must accept. */
const sentValue = (requests: string[], path: string, key: string) => {
  const url = requests.findLast(
    (request) => request.startsWith(path) && request.includes(`${key}=`)
  );
  assert.ok(url, `no ${path} request with ${key} in ${requests.join(' ')}`);
  const raw = url.split(`${key}=`)[1];
  assert.doesNotMatch(raw, /[:/?#[\]@!$&'()*+,;=]/);
  return decodeURIComponent(raw);
};

const mount = async (
  element: ReactNode,
  { path = '/', answers = {} as Record<string, unknown> } = {}
) => {
  const window = new Window({ url: 'http://localhost/' });
  const { document } = window;
  const globals = {
    window,
    document,
    IS_REACT_ACT_ENVIRONMENT: true,
    requestAnimationFrame: window.requestAnimationFrame.bind(window),
    cancelAnimationFrame: window.cancelAnimationFrame.bind(window),
    HTMLElement: window.HTMLElement,
    Element: window.Element,
    Node: window.Node,
    IntersectionObserver: window.IntersectionObserver,
    ResizeObserver: window.ResizeObserver,
    localStorage: window.localStorage,
  };
  const previous = Object.getOwnPropertyDescriptors(globalThis);
  Object.assign(globalThis, globals);
  const { createRoot } = await import('react-dom/client');
  const root = createRoot(document.body as unknown as HTMLElement);
  cleanup = async () => {
    await act(async () => root.unmount());
    await window.happyDOM.close();
    for (const key of Object.keys(globals)) {
      if (previous[key]) Object.defineProperty(globalThis, key, previous[key]);
      else Reflect.deleteProperty(globalThis, key);
    }
  };

  answers = {
    '/api/v1/settings/public': settings,
    '/api/v1/languages': [],
    '/api/v1/watchproviders/regions': [],
    '/api/v1/auth/me': { id: 1, permissions: 2, userType: 1, settings: {} },
    ...answers,
  };
  const requests: string[] = [];
  captureAxios(requests);
  await act(async () => {
    root.render(
      <HelmetProvider>
        <IntlProvider locale="en">
          <SWRConfig
            value={{
              provider: () => new Map(),
              fetcher: async (key: string) => {
                requests.push(key);
                return (
                  answers[key] ?? {
                    results: [],
                    keywords: [],
                    pageInfo: { results: 0, page: 1, pages: 1 },
                  }
                );
              },
            }}
          >
            <SettingsProvider currentSettings={settings}>
              <MemoryRouter initialEntries={[path]}>{element}</MemoryRouter>
            </SettingsProvider>
          </SWRConfig>
        </IntlProvider>
      </HelmetProvider>
    );
  });

  const type = async (selector: string, text: string) => {
    await act(async () => {
      const input = document.querySelector(selector);
      assert.ok(input, `no ${selector}`);
      // Bypass React's own input tracker, as a native keystroke would.
      Object.getOwnPropertyDescriptor(
        window.HTMLInputElement.prototype,
        'value'
      )!.set!.call(input, text);
      input.dispatchEvent(new window.Event('input', { bubbles: true }));
    });
    // Past the debounce.
    await act(async () => delay(350));
  };

  return { requests, type, document, window };
};

describe('typed text in query values', () => {
  it('is encoded, reserved characters included', () => {
    const reserved = ":/?#[]@!$&'()*+,;= %";
    const encoded = encodeURIExtraParams(reserved);
    assert.match(encoded, /^(%[0-9A-F]{2})+$/);
    assert.equal(decodeURIComponent(encoded), reserved);
  });

  it('reaches the keyword and studio searches as typed', async () => {
    const requests: string[] = [];
    captureAxios(requests);
    await loadKeywordOptions(TEXT);
    await loadCompanyOptions(TEXT);
    for (const kind of ['keyword', 'company']) {
      assert.equal(
        sentValue(requests, `/api/v1/search/${kind}`, 'query'),
        TEXT
      );
    }
  });

  it('reaches the log search as typed', async () => {
    const { requests, type } = await mount(<SettingsLogs />);
    await type('input[type="text"]', TEXT);
    assert.equal(sentValue(requests, '/api/v1/settings/logs', 'search'), TEXT);
  });

  it('reaches the blocklist search as typed', async () => {
    const { requests } = await mount(<Blocklist />, {
      path: `/blocklist?q=${encodeURIComponent(TEXT)}`,
    });
    assert.equal(sentValue(requests, '/api/v1/blocklist/', 'search'), TEXT);
  });

  it('reaches the user search as typed', async () => {
    const { requests, type } = await mount(<UserList />);
    await type('input[type="text"]', TEXT);
    assert.equal(sentValue(requests, '/api/v1/user?', 'q'), TEXT);
  });

  it('reaches the user picker search as typed', async () => {
    const { requests, type } = await mount(
      <UserSelector onChange={() => undefined} />
    );
    await type('input[role="combobox"]', TEXT);
    assert.equal(sentValue(requests, '/api/v1/user?', 'q'), TEXT);
  });

  it('is encoded once on the keyword pages', async () => {
    const { requests } = await mount(
      <>
        <DiscoverMovieKeyword />
        <DiscoverTvKeyword />
      </>,
      { path: '/?keywords=1%2C2' }
    );
    for (const kind of ['movies', 'tv']) {
      assert.equal(
        sentValue(requests, `/api/v1/discover/${kind}?`, 'keywords'),
        '1,2'
      );
    }
  });

  it('reaches a search slider and its page as saved', async () => {
    const { requests, document } = await mount(<Discover />, {
      answers: {
        '/api/v1/settings/discover': [
          {
            id: 1,
            type: DiscoverSliderType.TMDB_SEARCH,
            title: 'Search row',
            data: TEXT,
            enabled: true,
            isBuiltIn: false,
            order: 0,
          },
        ],
      },
    });
    await act(async () => delay(50));
    assert.equal(sentValue(requests, '/api/v1/search?', 'query'), TEXT);
    const link = document
      .querySelector('a[href^="/search?"]')
      ?.getAttribute('href');
    assert.equal(new URLSearchParams(link?.split('?')[1]).get('query'), TEXT);
  });

  for (const [name, type] of [
    ['trakt', DiscoverSliderType.TRAKT_LIST],
    ['mdblist', DiscoverSliderType.MDBLIST_LIST],
  ] as const) {
    it(`reaches the ${name} list search as typed`, async () => {
      const page = await mount(
        <CreateSlider
          onCreate={() => undefined}
          slider={{ id: 1, type, title: 'Row', data: '' }}
        />
      );
      const text = `best horror: Ocean's & 1+1`;
      await page.type('input[role="combobox"]', text);
      assert.equal(
        sentValue(
          page.requests,
          `/api/v1/discover/${name}/lists/search`,
          'query'
        ),
        text
      );
    });
  }
});

describe('the unrated titles filter', () => {
  it('can be turned back on over a saved default', async () => {
    let search = '';
    const Location = () => {
      search = useLocation().search;
      return null;
    };
    const { document, window } = await mount(
      <>
        <Location />
        <FilterSlideover
          show
          type="movie"
          currentFilters={{ includeNoRating: 'false' }}
          onClose={() => undefined}
        />
      </>
    );
    const toggle = document.querySelector('#includeNoRating');
    assert.ok(toggle, 'the toggle is shown');
    await act(async () => {
      toggle.dispatchEvent(new window.MouseEvent('click', { bubbles: true }));
    });
    assert.equal(new URLSearchParams(search).get('includeNoRating'), 'true');
  });
});
