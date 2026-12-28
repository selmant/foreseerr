import RequestButton from '@app/components/RequestButton';
import ServiceStatusBadges, {
  RequestedVersionBadges,
  ServiceSeasonBadges,
  useStandardLabel,
} from '@app/components/StatusBadge/ServiceStatusBadges';
import { SettingsProvider } from '@app/context/SettingsContext';
import { MediaRequestStatus, MediaStatus } from '@shared/constants/media';
import type Media from '@shared/entity/Media';
import type { RequestTarget } from '@shared/interfaces/api/requestInterfaces';
import type { PublicSettingsResponse } from '@shared/interfaces/api/settingsInterfaces';
import { Permission } from '@shared/lib/permissions';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { IntlProvider } from 'react-intl';
import { MemoryRouter } from 'react-router';
import { SWRConfig } from 'swr';

const DUB = 7;
const STANDARD: RequestTarget[] = ['standard'];
const BOTH: RequestTarget[] = ['standard', DUB];

const KIDS = 8;

const services = [
  { id: 0, name: 'Main', is4k: false, isDefault: true },
  {
    id: DUB,
    name: 'Dub',
    is4k: false,
    isDefault: false,
    buttonLabel: 'Türkçe Dublaj',
  },
  {
    id: KIDS,
    name: 'Kids',
    is4k: false,
    isDefault: false,
    buttonLabel: 'Kids',
  },
];

const media = (overrides: Partial<Media> = {}) =>
  ({
    id: 1,
    tmdbId: 603,
    status: MediaStatus.AVAILABLE,
    status4k: MediaStatus.UNKNOWN,
    requests: [],
    seasons: [],
    ...overrides,
  }) as unknown as Media;

const dubStatus = (status: MediaStatus) => ({
  serviceStatuses: [{ serviceId: DUB, status }],
});

const request = (overrides: object = {}, seasons: number[] = []) => {
  const status = MediaRequestStatus.PENDING;
  return {
    id: 5,
    status,
    is4k: false,
    isServiceRequest: true,
    serverId: DUB,
    requestedBy: { id: 2 },
    seasons: seasons.map((seasonNumber) => ({ seasonNumber, status })),
    episodes: [],
    ...overrides,
  } as unknown as Media['requests'][number];
};

/** Without `targets` the install has no labelled server. */
const render = (
  children: React.ReactNode,
  targets?: RequestTarget[],
  permissions: number = Permission.REQUEST
) =>
  renderToStaticMarkup(
    <SWRConfig
      value={{
        provider: () => new Map(),
        fallback: {
          '/api/v1/auth/me': {
            id: 1,
            permissions,
            ...(targets && {
              effectiveRequestTargets: { movie: targets, tv: targets },
            }),
          },
          '/api/v1/service/radarr': targets ? services : services.slice(0, 1),
          '/api/v1/service/sonarr': targets ? services : services.slice(0, 1),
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

const movieButton = (
  title: Media | undefined,
  targets?: RequestTarget[],
  permissions?: number
) =>
  render(
    <RequestButton
      mediaType="movie"
      tmdbId={603}
      media={title}
      onUpdate={() => undefined}
    />,
    targets,
    permissions
  );

const REQUEST = '<span>Request</span>';

describe('Request button of a movie', () => {
  it('is there while one of the versions is missing', () => {
    const nothing = undefined;
    const original = media();
    const dub = media({
      status: MediaStatus.UNKNOWN,
      ...dubStatus(MediaStatus.AVAILABLE),
    });
    const both = media(dubStatus(MediaStatus.AVAILABLE));

    for (const [targets, title, expected] of [
      [undefined, nothing, true],
      [undefined, original, false],
      [STANDARD, nothing, true],
      [STANDARD, original, false],
      [STANDARD, dub, true],
      [[DUB], nothing, true],
      [[DUB], original, true],
      [[DUB], dub, false],
      [BOTH, nothing, true],
      [BOTH, original, true],
      [BOTH, dub, true],
      [BOTH, both, false],
    ] as [RequestTarget[] | undefined, Media | undefined, boolean][]) {
      const markup = movieButton(title, targets);
      assert.equal(
        markup.includes(REQUEST),
        expected,
        JSON.stringify([targets, title?.status, title?.serviceStatuses])
      );
      // One button, whatever it asks for.
      assert.equal(markup.includes('Request Türkçe Dublaj'), false);
      assert.equal(markup.includes('Request options'), false);
    }
  });

  it('needs the permission and a title that is not blocklisted', () => {
    assert.equal(movieButton(media(), [DUB], 0), '');
    assert.equal(movieButton(media(), [DUB], Permission.REQUEST_TV), '');
    const blocklisted = media({ status: MediaStatus.BLOCKLISTED });
    assert.equal(movieButton(blocklisted, BOTH), '');
  });

  it('goes once the missing version is requested', () => {
    for (const status of [
      MediaRequestStatus.PENDING,
      MediaRequestStatus.APPROVED,
      MediaRequestStatus.FAILED,
    ]) {
      const title = media({ requests: [request({ status })] });
      assert.equal(movieButton(title, BOTH), '');
    }
  });

  it('gives a manager one entry for a group', () => {
    const group = { requestGroup: 'a' };
    const requests = [
      request(group),
      request({ ...group, id: 6, isServiceRequest: undefined, serverId: 0 }),
    ];
    const status = MediaStatus.PENDING;
    const manage = Permission.MANAGE_REQUESTS;
    const show = (title: Media) => movieButton(title, STANDARD, manage);
    assert.ok(show(media({ status, requests })).includes('View Request'));
    // Without the group these are two people's requests.
    const separate = requests.map((item) => ({
      ...item,
      requestGroup: undefined,
    }));
    assert.ok(
      show(media({ status, requests: separate })).includes('Approve 2 Requests')
    );
  });
});

describe('Request button of a series', () => {
  const button = (
    title: Media,
    targets: RequestTarget[],
    isShowComplete = true
  ) =>
    render(
      <RequestButton
        mediaType="tv"
        tmdbId={603}
        media={title}
        isShowComplete={isShowComplete}
        requestableSeasons={[1, 2]}
        episodeRequestsEnabled
        onUpdate={() => undefined}
      />,
      targets
    );

  it('stays until every version has every season', () => {
    const dub = (...seasons: number[]) =>
      media({ requests: [request({}, seasons)] });
    assert.ok(button(media(), BOTH).includes('Select Seasons…'));
    assert.ok(button(dub(1), BOTH).includes('Request More'));
    assert.equal(button(dub(1, 2), BOTH), '');
    assert.ok(button(dub(1, 2), BOTH, false).includes('Request More'));
    assert.equal(button(media(), STANDARD), '');
  });

  it('leaves the seasons of an own pending request to its editor', () => {
    const own = request({ requestedBy: { id: 1 } }, [1]);
    const markup = button(media({ requests: [own] }), [DUB]);
    assert.ok(markup.includes('View Request'));
    assert.equal(markup.includes('Request options'), false);
  });

  it('offers episodes only while the standard version needs them', () => {
    const fresh = media({ status: MediaStatus.UNKNOWN });
    // The other options are in the menu, which has a button of its own.
    assert.ok(button(fresh, STANDARD).includes('Request options'));
    assert.equal(button(fresh, [DUB]).includes('Request options'), false);
    assert.equal(button(media(), BOTH).includes('Request options'), false);
  });
});

describe('Status badges of a title', () => {
  const Badges = ({ title }: { title: Media }) => (
    <>
      <ServiceStatusBadges media={title} mediaType="movie" title="Title" main />
      <p>{useStandardLabel('movie', title)}</p>
      <ServiceStatusBadges media={title} mediaType="movie" title="Title" />
    </>
  );
  const badges = (targets: RequestTarget[], permissions?: number) =>
    render(
      <Badges title={media(dubStatus(MediaStatus.PROCESSING))} />,
      targets,
      permissions
    );

  it('name the other versions of someone who gets the standard one', () => {
    const markup = badges(BOTH);
    assert.ok(markup.startsWith('<p></p>'), markup);
    assert.ok(markup.includes('Türkçe Dublaj: Requested'));
  });

  it('put the version of someone without the standard one first', () => {
    const [main, others] = badges([DUB]).split('<p>Standard</p>');
    assert.ok(main.includes('Requested'));
    assert.equal(main.includes('Türkçe Dublaj'), false);
    assert.equal(others, '');
  });

  it('name every version of someone with several but not the standard', () => {
    const [main, others] = badges([DUB, KIDS]).split('<p>Standard</p>');
    assert.ok(main.includes('Türkçe Dublaj: Requested'), main);
    assert.equal(others, '');

    const seasonStatuses = { 1: MediaStatus.AVAILABLE };
    const title = media({
      serviceStatuses: [
        { serviceId: DUB, status: MediaStatus.AVAILABLE, seasonStatuses },
      ],
    });
    const season = (targets: RequestTarget[]) =>
      render(
        <ServiceSeasonBadges media={title} seasonNumber={1} main />,
        targets
      );
    assert.ok(season([DUB, KIDS]).includes('Türkçe Dublaj: Available'));
    assert.equal(season([DUB]).includes('Türkçe Dublaj'), false);
  });

  it('leave out versions that only a manager needs to know about', () => {
    assert.equal(badges(STANDARD), '<p></p>');
    assert.ok(
      badges(STANDARD, Permission.MANAGE_REQUESTS).includes(
        'Türkçe Dublaj: Requested'
      )
    );
  });

  it('list the versions a dialog would ask for', () => {
    const list = (title: Media | undefined, targets: RequestTarget[]) =>
      render(
        <RequestedVersionBadges
          media={title}
          mediaType="movie"
          targets={targets}
        />,
        BOTH
      );
    const partly = list(media(), BOTH);
    assert.ok(partly.includes('Standard: Available'));
    assert.ok(partly.includes('Türkçe Dublaj: Not Requested'));
    for (const targets of [BOTH, [DUB]]) {
      assert.ok(list(undefined, targets).includes('>Not Requested<'));
    }
    assert.equal(list(media(), [DUB]).includes('Türkçe Dublaj'), false);
  });
});
