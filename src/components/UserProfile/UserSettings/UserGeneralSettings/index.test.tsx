import UserGeneralSettings from '@app/components/UserProfile/UserSettings/UserGeneralSettings';
import { SettingsContext } from '@app/context/SettingsContext';
import { MediaServerType } from '@shared/constants/server';
import type { UserSettingsGeneralResponse } from '@shared/interfaces/api/userSettingsInterfaces';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { useContext } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { HelmetProvider } from 'react-helmet-async';
import { IntlProvider } from 'react-intl';
import { MemoryRouter, Route, Routes } from 'react-router';
import { SWRConfig } from 'swr';

const Settings = ({ server }: { server: MediaServerType }) => {
  const settings = useContext(SettingsContext);
  return (
    <SettingsContext.Provider
      value={{
        ...settings,
        currentSettings: {
          ...settings.currentSettings,
          mediaServerType: server,
        },
      }}
    >
      <UserGeneralSettings />
    </SettingsContext.Provider>
  );
};

/** The options of the version select, the chosen one with a star. */
const options = (
  settings: UserSettingsGeneralResponse,
  server = MediaServerType.JELLYFIN
) => {
  const markup = renderToStaticMarkup(
    <HelmetProvider>
      <SWRConfig
        value={{
          provider: () => new Map(),
          fallback: {
            '/api/v1/auth/me': { id: 1, permissions: 2, warnings: [] },
            '/api/v1/user/2': { id: 2, permissions: 32, warnings: [] },
            '/api/v1/user/2/settings/main': settings,
            '/api/v1/service/radarr': [
              { id: 0, name: 'Main' },
              { id: 1, name: 'Dub', buttonLabel: 'Türkçe Dublaj' },
            ],
            '/api/v1/service/sonarr': [
              { id: 1, name: 'Dub', buttonLabel: 'türkçe  dublaj' },
              { id: 2, name: 'Kids', buttonLabel: 'Kids' },
            ],
          },
        }}
      >
        <IntlProvider locale="en" onError={() => undefined}>
          <MemoryRouter initialEntries={['/users/2/settings']}>
            <Routes>
              <Route
                path="/users/:userId/settings"
                element={<Settings server={server} />}
              />
            </Routes>
          </MemoryRouter>
        </IntlProvider>
      </SWRConfig>
    </HelmetProvider>
  );
  const select = markup.match(/<select[^>]*id="playVersion".*?<\/select>/)?.[0];
  return select?.match(/<option.*?<\/option>/g)?.map((option) => {
    const text = option.slice(
      option.indexOf('>') + 1,
      option.lastIndexOf('</option>')
    );
    return option.includes('selected') ? `${text}*` : text;
  });
};

describe('Version to Play First', () => {
  it('offers each version name once', () => {
    assert.deepEqual(options({ playVersion: null }), [
      'As the library orders them*',
      'Standard',
      'Türkçe Dublaj',
      'Kids',
    ]);
    assert.deepEqual(options({ playVersion: 'Kids' })?.slice(-1), ['Kids*']);
  });

  it('is only there with a named server and Jellyfin', () => {
    assert.equal(options({}), undefined);
    assert.equal(
      options({ playVersion: null }, MediaServerType.PLEX),
      undefined
    );
  });
});
