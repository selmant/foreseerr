import RequestBlock from '@app/components/RequestBlock';
import RequestStatusBadges from '@app/components/RequestStatusBadges';
import StatusBadge from '@app/components/StatusBadge';
import { SettingsProvider } from '@app/context/SettingsContext';
import useRequestedCopy from '@app/hooks/useRequestedCopy';
import globalMessages from '@app/i18n/globalMessages';
import {
  MediaRequestStatus,
  MediaStatus,
  MediaType,
} from '@shared/constants/media';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import type { PublicSettingsResponse } from '@shared/interfaces/api/settingsInterfaces';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { IntlProvider } from 'react-intl';
import { MemoryRouter } from 'react-router';
import { SWRConfig } from 'swr';

const MAIN = { id: 0, name: 'Main', is4k: false, isDefault: true };
const DUB = {
  id: 7,
  name: 'Dub',
  is4k: false,
  isDefault: false,
  buttonLabel: 'Türkçe Dublaj',
};

const request = (overrides: Partial<MediaRequest> = {}) =>
  ({
    id: 5,
    type: 'movie',
    status: MediaRequestStatus.COMPLETED,
    is4k: false,
    isServiceRequest: true,
    serverId: DUB.id,
    createdAt: '2026-01-01T00:00:00.000Z',
    requestedBy: { id: 2, displayName: 'Requester', avatar: '/avatar.png' },
    seasons: [],
    episodes: [],
    media: { id: 1, tmdbId: 603, status: MediaStatus.AVAILABLE },
    ...overrides,
  }) as unknown as MediaRequest;

const Copy = ({ item }: { item: MediaRequest }) => {
  const copy = useRequestedCopy(item);
  return (
    <>
      <StatusBadge status={copy.status} label={copy.label} />
      <p>{copy.statusText(globalMessages.declined)}</p>
    </>
  );
};

/** Without `servers` the list is still loading. */
const render = (children: React.ReactNode, servers?: object[]) =>
  renderToStaticMarkup(
    <SWRConfig
      value={{
        provider: () => new Map(),
        fallback: {
          '/api/v1/auth/me': { id: 1, permissions: 0 },
          ...(servers && {
            '/api/v1/service/radarr': servers,
            '/api/v1/service/sonarr': servers,
          }),
        },
      }}
    >
      <IntlProvider locale="en" onError={() => undefined}>
        <SettingsProvider currentSettings={{} as PublicSettingsResponse}>
          <MemoryRouter>{children}</MemoryRouter>
        </SettingsProvider>
      </IntlProvider>
    </SWRConfig>
  );

describe('useRequestedCopy', () => {
  it('names the server of a request', () => {
    const markup = render(<Copy item={request()} />, [MAIN, DUB]);
    assert.ok(markup.includes('Türkçe Dublaj: Completed'));
    assert.ok(markup.includes('<p>Türkçe Dublaj: Declined</p>'));
  });

  it('says so when that server was removed', () => {
    for (const type of [MediaType.MOVIE, MediaType.TV]) {
      // An install can be left without any server.
      for (const servers of [[MAIN], []]) {
        const markup = render(<Copy item={request({ type })} />, servers);
        assert.ok(markup.includes('Removed server 7: Completed'));
        assert.ok(markup.includes('<p>Removed server 7: Declined</p>'));
      }
    }
  });

  it('does not call a server removed while the list loads', () => {
    const markup = render(<Copy item={request()} />);
    assert.equal(markup.includes('Removed server'), false);
    assert.ok(markup.includes('<p>Declined</p>'));
  });

  it('leaves the other requests without a label', () => {
    const item = request({ isServiceRequest: false });
    const markup = render(<Copy item={item} />, [MAIN]);
    assert.ok(markup.includes('Available'));
    assert.ok(markup.includes('<p>Declined</p>'));
  });
});

/** The other half of a group: the standard version of the same title. */
const standard = request({
  id: 4,
  status: MediaRequestStatus.PENDING,
  isServiceRequest: undefined,
  serverId: MAIN.id,
  media: { id: 1, tmdbId: 603, status: MediaStatus.PENDING },
} as Partial<MediaRequest>);

describe('RequestStatusBadges', () => {
  const badges = (...requests: MediaRequest[]) =>
    render(<RequestStatusBadges requests={requests} title="Title" />, [
      MAIN,
      DUB,
    ]);

  it('names every version of a group', () => {
    const markup = badges(
      standard,
      request({ status: MediaRequestStatus.FAILED })
    );
    assert.ok(markup.includes('Standard: Pending'));
    assert.ok(markup.includes('Türkçe Dublaj: Failed'));
  });

  it('tells removed servers apart', () => {
    const status = MediaRequestStatus.DECLINED;
    const markup = badges(
      standard,
      request({ status, serverId: 8 }),
      request({ id: 6, status, serverId: 9 })
    );
    assert.ok(markup.includes('Removed server 8: Declined'));
    assert.ok(markup.includes('Removed server 9: Declined'));
  });

  it('shows a standard request alone as before', () => {
    const markup = badges(standard);
    assert.ok(markup.includes('Pending'));
    assert.equal(markup.includes('Standard'), false);
  });
});

describe('RequestBlock', () => {
  const block = (requests: MediaRequest[], servers?: object[]) =>
    render(<RequestBlock requests={requests} />, servers);

  it('marks a request whose server was removed', () => {
    assert.ok(block([request()], [MAIN]).includes('Removed server'));
    assert.ok(block([request()], [MAIN, DUB]).includes('Türkçe Dublaj'));
    assert.equal(block([request()]).includes('Removed server'), false);
    assert.equal(
      block([request({ isServiceRequest: false })], [MAIN]).includes(
        'Removed server'
      ),
      false
    );
  });

  it('decides on a group once and deletes its versions one by one', () => {
    const count = (markup: string, text: string) =>
      markup.split(`<span>${text}</span>`).length - 1;
    const dub = request({ status: MediaRequestStatus.PENDING });
    const pending = block([standard, dub], [MAIN, DUB]);
    assert.ok(pending.includes('Standard: Pending'));
    assert.ok(pending.includes('Türkçe Dublaj: Pending'));
    assert.equal(count(pending, 'Approve'), 1);
    assert.equal(count(pending, 'Decline'), 1);
    assert.equal(pending.includes('Delete'), false);

    const done = block(
      [{ ...standard, status: MediaRequestStatus.APPROVED }, request()],
      [MAIN, DUB]
    );
    assert.equal(count(done, 'Approve'), 0);
    assert.equal(count(done, 'Delete Standard Request'), 1);
    assert.equal(count(done, 'Delete Türkçe Dublaj Request'), 1);
  });
});
