import PlayerSettingsPage from '@app/pages/player-settings';
import FormerPlayerPage from '@app/pages/profile/settings/player';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { HelmetProvider } from 'react-helmet-async';
import { IntlProvider } from 'react-intl';
import { MemoryRouter, Navigate } from 'react-router';
import { SWRConfig } from 'swr';
import DesktopAppControls from './DesktopAppControls';
import Sidebar from './Sidebar';

const renderPlayerSettings = (inApp: boolean) => {
  const original = Object.getOwnPropertyDescriptor(globalThis, 'window');
  Object.defineProperty(globalThis, 'window', {
    configurable: true,
    value: inApp
      ? { foreseerrPlayer: { version: 1, request: async () => {} } }
      : {},
  });
  try {
    return renderToStaticMarkup(
      <HelmetProvider>
        <IntlProvider locale="en">
          <SWRConfig
            value={{
              provider: () => new Map(),
              fallback: { '/api/v1/auth/me': { id: 2, permissions: 0 } },
            }}
          >
            <MemoryRouter initialEntries={['/player-settings']}>
              <Sidebar
                setClosed={() => {}}
                open={false}
                pendingRequestsCount={0}
                activeInterventionsCount={0}
                openIssuesCount={0}
              />
              <DesktopAppControls variant="menu" />
              <PlayerSettingsPage />
            </MemoryRouter>
          </SWRConfig>
        </IntlProvider>
      </HelmetProvider>
    );
  } finally {
    if (original) Object.defineProperty(globalThis, 'window', original);
    else Reflect.deleteProperty(globalThis, 'window');
  }
};

describe('Desktop player settings', () => {
  it('shows the active page above Quit in both layouts for a regular user', () => {
    const markup = renderPlayerSettings(true);
    assert.equal(markup.match(/href="\/player-settings"/g)?.length, 2);
    assert.equal(markup.match(/aria-current="page"/g)?.length, 2);
    assert.equal(
      markup.match(
        /Player Settings<\/a><button[^>]*data-testid="native-quit-app"/g
      )?.length,
      2
    );
    assert.match(markup, /Customize subtitles, audio and video playback/);
    assert.doesNotMatch(markup, /href="\/settings"/);
  });

  it('hides the controls and the settings page in a browser', () => {
    assert.doesNotMatch(
      renderPlayerSettings(false),
      /Player Settings|Quit Foreseerr|Customize subtitles/
    );
  });

  it('redirects existing profile bookmarks without adding a history entry', () => {
    const redirect = FormerPlayerPage();
    assert.equal(redirect.type, Navigate);
    assert.equal(redirect.props.to, '/player-settings');
    assert.equal(redirect.props.replace, true);
  });
});
