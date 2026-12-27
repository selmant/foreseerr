import { MediaRequestStatus, MediaStatus } from '@shared/constants/media';
import type Media from '@shared/entity/Media';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import type { ServiceCommonServer } from '@shared/interfaces/api/serviceInterfaces';
import type { DownloadingItem } from '@shared/lib/downloadtracker';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  changedTargets,
  additionalTargets,
  versionStatus,
  coveredSeasons,
  editedRequests,
  entryRequests,
  groupRequests,
  isAvailable,
  isLabelledServer,
  isMissing,
  mainStatus,
  matchesSlot,
  requestedCopy,
  retainedSeasons,
  requestedSeasons,
  slotCoveredSeasons,
  slotDownloads,
  slotSeasonStatus,
  slotStatus,
} from './serviceRequestStatus';

const DUB = 7;
const OTHER = 8;

const request = (overrides: Partial<MediaRequest> = {}, seasons?: number[]) =>
  ({
    id: 1,
    status: MediaRequestStatus.PENDING,
    is4k: false,
    isServiceRequest: true,
    serverId: DUB,
    seasons: (seasons ?? []).map((seasonNumber) => ({
      seasonNumber,
      status: overrides.status ?? MediaRequestStatus.PENDING,
    })),
    episodes: [],
    ...overrides,
  }) as MediaRequest;

/** A title whose standard copy is complete. */
const media = (overrides: Partial<Media> = {}) =>
  ({
    id: 1,
    status: MediaStatus.AVAILABLE,
    status4k: MediaStatus.UNKNOWN,
    requests: [],
    seasons: [
      {
        seasonNumber: 1,
        status: MediaStatus.AVAILABLE,
        status4k: MediaStatus.UNKNOWN,
      },
      {
        seasonNumber: 2,
        status: MediaStatus.AVAILABLE,
        status4k: MediaStatus.PROCESSING,
      },
    ],
    ...overrides,
  }) as Media;

const stored = (
  status: MediaStatus,
  seasonStatuses?: Record<string, MediaStatus>
) => [{ serviceId: DUB, status, seasonStatuses }];

describe('isLabelledServer', () => {
  it('needs a label that is not blank', () => {
    const server = (buttonLabel?: string | null) =>
      ({ id: 1, buttonLabel }) as ServiceCommonServer;
    assert.equal(isLabelledServer(server('Dub')), true);
    for (const label of [undefined, null, '', '  ']) {
      assert.equal(isLabelledServer(server(label)), false);
    }
  });
});

describe('matchesSlot', () => {
  it('keeps the standard, the 4K and each labelled copy apart', () => {
    const standard = request({ isServiceRequest: false, serverId: DUB });
    const uhd = request({ isServiceRequest: undefined, is4k: true });
    const dub = request();
    const other = request({ serverId: OTHER });
    const slots = [
      [false, undefined],
      [true, undefined],
      [false, DUB],
      [false, OTHER],
    ] as const;

    [standard, uhd, dub, other].forEach((item, own) =>
      slots.forEach(([is4k, serverId], slot) =>
        assert.equal(matchesSlot(item, is4k, serverId), own === slot)
      )
    );
  });
});

describe('slotStatus', () => {
  it('is unknown for an available original without a dub', () => {
    assert.equal(slotStatus(media(), DUB), MediaStatus.UNKNOWN);
    assert.equal(slotStatus(undefined, DUB), MediaStatus.UNKNOWN);
  });

  it('reads the status of its own server only', () => {
    const title = media({ serviceStatuses: stored(MediaStatus.AVAILABLE) });
    assert.equal(slotStatus(title, DUB), MediaStatus.AVAILABLE);
    assert.equal(slotStatus(title, OTHER), MediaStatus.UNKNOWN);
  });

  it('falls back to its open request', () => {
    for (const [status, expected] of [
      [MediaRequestStatus.PENDING, MediaStatus.PENDING],
      [MediaRequestStatus.APPROVED, MediaStatus.PROCESSING],
      [MediaRequestStatus.FAILED, 'failed'],
      [MediaRequestStatus.DECLINED, MediaStatus.UNKNOWN],
      [MediaRequestStatus.COMPLETED, MediaStatus.UNKNOWN],
    ] as const) {
      const requests = [request({ status })];
      assert.equal(slotStatus(media({ requests }), DUB), expected);
      assert.equal(slotStatus(media({ requests }), OTHER), MediaStatus.UNKNOWN);
    }
  });

  it('ignores requests for the standard and 4K copies', () => {
    const requests = [
      request({ isServiceRequest: false }),
      request({ isServiceRequest: false, is4k: true }),
    ];
    assert.equal(slotStatus(media({ requests }), DUB), MediaStatus.UNKNOWN);
  });

  it('shows a removed copy until it is requested again', () => {
    const serviceStatuses = stored(MediaStatus.DELETED);
    assert.equal(
      slotStatus(media({ serviceStatuses }), DUB),
      MediaStatus.DELETED
    );
    for (const [status, expected] of [
      [MediaRequestStatus.PENDING, MediaStatus.PENDING],
      [MediaRequestStatus.FAILED, 'failed'],
    ] as const) {
      assert.equal(
        slotStatus(
          media({ serviceStatuses, requests: [request({ status })] }),
          DUB
        ),
        expected
      );
    }
  });

  it('shows a failure over the processing status that approval left', () => {
    const serviceStatuses = stored(MediaStatus.PROCESSING);
    const failed = request({ status: MediaRequestStatus.FAILED });
    assert.equal(
      slotStatus(media({ serviceStatuses, requests: [failed] }), DUB),
      'failed'
    );
    assert.equal(
      slotStatus(
        media({
          serviceStatuses,
          requests: [failed, request({ status: MediaRequestStatus.APPROVED })],
        }),
        DUB
      ),
      MediaStatus.PROCESSING
    );
  });

  it('answers for one season', () => {
    const title = media({
      serviceStatuses: stored(MediaStatus.PARTIALLY_AVAILABLE, {
        1: MediaStatus.AVAILABLE,
      }),
      requests: [request({}, [2])],
    });
    assert.equal(slotStatus(title, DUB, 1), MediaStatus.AVAILABLE);
    assert.equal(slotStatus(title, DUB, 2), MediaStatus.PENDING);
    assert.equal(slotStatus(title, DUB, 3), MediaStatus.UNKNOWN);
  });

  it('answers for the standard version too', () => {
    const requests = [request({ isServiceRequest: undefined }, [3])];
    const title = media({ requests });
    assert.equal(slotStatus(title, 'standard'), MediaStatus.AVAILABLE);
    assert.equal(slotStatus(title, 'standard', 1), MediaStatus.AVAILABLE);
    assert.equal(slotStatus(title, 'standard', 3), MediaStatus.PENDING);
    assert.equal(slotStatus(title, 'standard', 4), MediaStatus.UNKNOWN);
  });
});

describe('slotSeasonStatus', () => {
  it('reads the season from the right copy', () => {
    const title = media({
      serviceStatuses: stored(MediaStatus.PROCESSING, {
        2: MediaStatus.PARTIALLY_AVAILABLE,
      }),
    });
    assert.equal(slotSeasonStatus(title, 2, false), MediaStatus.AVAILABLE);
    assert.equal(slotSeasonStatus(title, 2, true), MediaStatus.PROCESSING);
    assert.equal(
      slotSeasonStatus(title, 2, false, DUB),
      MediaStatus.PARTIALLY_AVAILABLE
    );
    assert.equal(slotSeasonStatus(title, 1, false, DUB), MediaStatus.UNKNOWN);
    assert.equal(slotSeasonStatus(title, 9, false), MediaStatus.UNKNOWN);
  });
});

describe('slotCoveredSeasons', () => {
  it('leaves every season of an available original open for a dub', () => {
    assert.deepEqual(slotCoveredSeasons(media(), false), [1, 2]);
    assert.deepEqual(slotCoveredSeasons(media(), true), [2]);
    assert.deepEqual(slotCoveredSeasons(media(), false, DUB), []);
  });

  it('counts open requests, failed ones too, and stored seasons', () => {
    const title = media({
      serviceStatuses: stored(MediaStatus.PARTIALLY_AVAILABLE, {
        1: MediaStatus.AVAILABLE,
        2: MediaStatus.DELETED,
        3: MediaStatus.PROCESSING,
      }),
      requests: [
        request({ status: MediaRequestStatus.FAILED }, [4]),
        request({ status: MediaRequestStatus.DECLINED }, [5]),
      ],
    });
    assert.deepEqual(slotCoveredSeasons(title, false, DUB), [4, 1, 3]);
    assert.deepEqual(slotCoveredSeasons(title, false, DUB, [4]), [1, 3]);
    assert.deepEqual(slotCoveredSeasons(title, false, OTHER), []);
  });

  it('lets an episode request grow into its whole season', () => {
    const title = media({
      requests: [
        request({
          isServiceRequest: false,
          is4k: true,
          episodes: [{ seasonNumber: 2 }] as MediaRequest['episodes'],
        }),
      ],
    });
    assert.deepEqual(slotCoveredSeasons(title, true), []);
  });
});

describe('coveredSeasons', () => {
  it('offers a season while any version needs it', () => {
    // The standard version has seasons 1 and 2, the dub is asked for 2.
    const title = media({ requests: [request({}, [2])] });
    assert.deepEqual(coveredSeasons(title, ['standard']), [1, 2]);
    assert.deepEqual(coveredSeasons(title, [DUB]), [2]);
    assert.deepEqual(coveredSeasons(title, ['standard', DUB]), [2]);
    assert.deepEqual(coveredSeasons(title, ['standard', DUB, OTHER]), []);
  });

  it('leaves the seasons of an edited request open', () => {
    const title = media({ requests: [request({}, [2])] });
    assert.deepEqual(coveredSeasons(title, [DUB], [2]), []);
  });
});

describe('isMissing', () => {
  it('looks at one version only', () => {
    assert.equal(isMissing(undefined, 'standard'), true);
    assert.equal(isMissing(undefined, DUB), true);
    assert.equal(isMissing(media(), 'standard'), false);
    assert.equal(isMissing(media(), DUB), true);
    const both = media({ serviceStatuses: stored(MediaStatus.AVAILABLE) });
    assert.equal(isMissing(both, DUB), false);
  });

  it('is over once a version is asked for, even after a failure', () => {
    for (const status of [
      MediaRequestStatus.PENDING,
      MediaRequestStatus.APPROVED,
      MediaRequestStatus.FAILED,
    ]) {
      const requests = [request({ status })];
      assert.equal(isMissing(media({ requests }), DUB), false);
    }
  });

  it('covers a deleted version until it is requested again', () => {
    const deleted = { status: MediaStatus.DELETED };
    assert.equal(isMissing(media(deleted), 'standard'), true);
    const requests = [request({ isServiceRequest: undefined })];
    assert.equal(isMissing(media({ ...deleted, requests }), 'standard'), false);
    // Somebody asked for the dub, which leaves the standard version missing.
    assert.equal(
      isMissing(media({ ...deleted, requests: [request()] }), 'standard'),
      true
    );
  });
});

describe('mainStatus', () => {
  const title = media({ serviceStatuses: stored(MediaStatus.PROCESSING) });

  it('is that of the standard version when it is one of the targets', () => {
    assert.equal(mainStatus(title, ['standard']), MediaStatus.AVAILABLE);
    assert.equal(mainStatus(title, ['standard', DUB]), MediaStatus.AVAILABLE);
    assert.equal(mainStatus(undefined, ['standard']), undefined);
    assert.equal(isAvailable(title, ['standard', DUB]), true);
  });

  it('is that of the labelled server otherwise', () => {
    assert.equal(mainStatus(title, [DUB]), MediaStatus.PROCESSING);
    assert.equal(mainStatus(title, [OTHER]), MediaStatus.UNKNOWN);
    assert.equal(isAvailable(title, [DUB]), false);
  });

  it('is blocklisted for everybody', () => {
    const blocklisted = media({ status: MediaStatus.BLOCKLISTED });
    assert.equal(mainStatus(blocklisted, [DUB]), MediaStatus.BLOCKLISTED);
  });
});

describe('groups of requests', () => {
  const dub = request({ id: 1, requestGroup: 'a' }, [1, 2]);
  const other = request({ id: 2, isServiceRequest: undefined });
  const standard = request(
    { id: 3, requestGroup: 'a', isServiceRequest: undefined, serverId: 0 },
    [2]
  );

  it('are one entry with the standard version first', () => {
    assert.deepEqual(
      groupRequests([dub, other, standard]).map((entry) =>
        entry.map(({ id }) => id)
      ),
      [[3, 1], [2]]
    );
  });

  it('list the versions in one order, however they were loaded', () => {
    const third = request({ id: 4, requestGroup: 'a', serverId: OTHER });
    for (const loaded of [
      [standard, dub, third],
      [third, dub, standard],
      [dub, standard, third],
      [third, standard, dub],
    ]) {
      assert.deepEqual(
        groupRequests(loaded).map((entry) => entry.map(({ id }) => id)),
        [[3, 1, 4]]
      );
    }
  });

  it('are edited as a whole, as far as they are pending', () => {
    const ids = (requests: MediaRequest[], edited: MediaRequest) =>
      editedRequests(media({ requests }), edited).map(({ id }) => id);
    assert.deepEqual(ids([dub, other, standard], dub), [3, 1]);
    assert.deepEqual(ids([other, standard], dub), [3]);
    assert.deepEqual(ids([dub, other, standard], other), [2]);
    assert.deepEqual(
      ids([dub, { ...standard, status: MediaRequestStatus.APPROVED }], dub),
      [1]
    );
    assert.deepEqual(editedRequests<MediaRequest>(undefined, dub), [dub]);
  });

  it('come from the versions of an entry in the request list', () => {
    const versions = [
      { requestId: 3, serviceId: null, status: MediaRequestStatus.PENDING },
      { requestId: 1, serviceId: DUB, status: MediaRequestStatus.FAILED },
    ].map((version) => ({ ...version, mediaStatus: MediaStatus.UNKNOWN }));
    const [first, second] = entryRequests(standard, versions);
    // The entry can be newer than the list it came from.
    assert.equal(first, standard);
    assert.deepEqual(
      [second.id, second.status, second.isServiceRequest, second.serverId],
      [1, MediaRequestStatus.FAILED, true, DUB]
    );
    assert.deepEqual(entryRequests(other), [other]);
  });

  it('keep the seasons each version was asked for', () => {
    const version = { mediaStatus: MediaStatus.UNKNOWN, status: dub.status };
    const entry = entryRequests(standard, [
      { ...version, requestId: 3, serviceId: null, seasons: standard.seasons },
      { ...version, requestId: 1, serviceId: DUB, seasons: dub.seasons },
    ]);
    const numbers = (seasons: MediaRequest['seasons']) =>
      seasons.map(({ seasonNumber }) => seasonNumber);
    assert.deepEqual(
      entry.map(({ seasons }) => numbers(seasons)),
      [[2], [1, 2]]
    );
    // The entry stands for all of them.
    assert.deepEqual(numbers(requestedSeasons(entry)), [1, 2]);
    assert.deepEqual(requestedSeasons([other]), []);
  });
});

describe('requestedCopy', () => {
  const downloads = [{ downloadId: 'dub' }] as DownloadingItem[];
  const title = media({
    jellyfinMediaId: 'original',
    serviceUrl: 'http://radarr/movie/1',
    serviceStatuses: [
      {
        serviceId: DUB,
        status: MediaStatus.PROCESSING,
        serviceUrl: 'http://dub/movie/1',
        downloadStatus: downloads,
      },
    ],
  });

  it('describes the labelled copy without a link to the original', () => {
    assert.deepEqual(
      requestedCopy(
        request({ media: title, status: MediaRequestStatus.APPROVED })
      ),
      {
        status: MediaStatus.PROCESSING,
        downloadStatus: downloads,
        serviceUrl: 'http://dub/movie/1',
      }
    );
    assert.deepEqual(slotDownloads(title, OTHER), []);
  });

  it('keeps a removed series deleted until a new request is pending', () => {
    const removed = media({
      serviceStatuses: [
        { serviceId: DUB, status: MediaStatus.DELETED, seasonStatuses: null },
      ],
    });
    const statusFor = (status: MediaRequestStatus) =>
      requestedCopy(
        request(
          { type: 'tv' as MediaRequest['type'], media: removed, status },
          [1]
        )
      ).status;
    assert.equal(statusFor(MediaRequestStatus.COMPLETED), MediaStatus.DELETED);
    assert.equal(statusFor(MediaRequestStatus.PENDING), MediaStatus.PENDING);
    assert.equal(statusFor(MediaRequestStatus.FAILED), 'failed');
  });

  it('stays completed when the status of its server is gone', () => {
    const copy = (overrides: Partial<MediaRequest>) =>
      requestedCopy(request({ media: media(), ...overrides })).status;
    const status = MediaRequestStatus.COMPLETED;
    assert.equal(copy({ status }), 'completed');
    // Another server's status says nothing about this copy.
    assert.equal(copy({ status, media: title, serverId: OTHER }), 'completed');
    // A stored status is more precise, and other requests keep theirs.
    assert.equal(copy({ status, media: title }), MediaStatus.PROCESSING);
    assert.equal(
      copy({
        status,
        media: media({ serviceStatuses: stored(MediaStatus.DELETED) }),
      }),
      MediaStatus.DELETED
    );
    assert.equal(
      copy({ status: MediaRequestStatus.APPROVED }),
      MediaStatus.PROCESSING
    );
    assert.equal(
      copy({ status, isServiceRequest: false }),
      MediaStatus.AVAILABLE
    );
  });

  it('describes the standard copy as before', () => {
    assert.deepEqual(
      requestedCopy(request({ media: title, isServiceRequest: undefined })),
      {
        status: MediaStatus.AVAILABLE,
        downloadStatus: undefined,
        serviceUrl: 'http://radarr/movie/1',
        jellyfinItemId: 'original',
      }
    );
  });
});

it('submits only edited target lists, including explicit resets to inherited routing', () => {
  const before = { movie: [7], tv: [3] };
  assert.equal(changedTargets(before, { movie: [7], tv: [3] }), undefined);
  assert.deepEqual(changedTargets(before, { movie: [7], tv: null }), {
    tv: null,
  });
  assert.deepEqual(changedTargets(before, { movie: ['standard'], tv: [3] }), {
    movie: ['standard'],
  });
});

describe('additional status badges', () => {
  const standard = request({ isServiceRequest: false }, [1]);
  it('adds only missing configured copies, without changing request membership', () => {
    const group = [standard];
    assert.deepEqual(additionalTargets(group, ['standard', DUB]), [DUB]);
    assert.deepEqual(group, [standard]);
    assert.deepEqual(additionalTargets([request()], ['standard', DUB]), [
      'standard',
    ]);
    assert.deepEqual(
      additionalTargets([standard, request()], ['standard', DUB]),
      []
    );
    assert.deepEqual(additionalTargets(group, ['standard']), []);
    assert.deepEqual(
      additionalTargets([request({ is4k: true })], ['standard', DUB]),
      []
    );
  });
  it('does not treat a later available season as a download for the requested season', () => {
    const title = media({
      serviceStatuses: stored(MediaStatus.PARTIALLY_AVAILABLE, {
        1: MediaStatus.PROCESSING,
        2: MediaStatus.AVAILABLE,
      }),
    });
    assert.equal(versionStatus(title, DUB, [1]), MediaStatus.PROCESSING);
    assert.equal(versionStatus(title, DUB, [2]), MediaStatus.AVAILABLE);
    assert.equal(
      versionStatus(title, DUB, [1, 2]),
      MediaStatus.PARTIALLY_AVAILABLE
    );
    assert.equal(versionStatus(title, DUB, [3]), MediaStatus.UNKNOWN);
    assert.equal(versionStatus(title, 'standard', [1]), MediaStatus.AVAILABLE);
  });
  it('includes earlier pending requests and movie status', () => {
    assert.equal(
      versionStatus(media({ requests: [request()] }), DUB, []),
      MediaStatus.PENDING
    );
    assert.equal(versionStatus(media(), DUB, []), MediaStatus.UNKNOWN);
  });
});

it('uses child statuses for named series even when another season is available', () => {
  const r = request(
    {
      type: 'tv' as MediaRequest['type'],
      status: MediaRequestStatus.APPROVED,
      media: media({
        serviceStatuses: stored(MediaStatus.PARTIALLY_AVAILABLE, {
          1: MediaStatus.PROCESSING,
          2: MediaStatus.AVAILABLE,
        }),
      }),
    },
    [1]
  );
  r.seasons[0].status = MediaRequestStatus.FAILED;
  assert.equal(requestedCopy(r).status, 'failed');
  assert.equal(
    slotStatus({ ...r.media, requests: [r] }, DUB),
    MediaStatus.PARTIALLY_AVAILABLE
  );
  r.status = MediaRequestStatus.PENDING;
  r.seasons[0].status = MediaRequestStatus.PENDING;
  r.media.serviceStatuses = stored(MediaStatus.PARTIALLY_AVAILABLE, {
    2: MediaStatus.AVAILABLE,
  });
  assert.equal(requestedCopy(r).status, MediaStatus.PENDING);
});
it('retains only seasons charged to the same user by unchanged siblings', () => {
  const other = request(
    {
      status: MediaRequestStatus.COMPLETED,
      requestGroup: 'g',
      requestedBy: { id: 1 } as MediaRequest['requestedBy'],
    },
    [5]
  );
  const siblings = [
    other,
    request({
      ...other,
      status: MediaRequestStatus.PENDING,
      seasons: request({}, [5, 6]).seasons,
    }),
  ];
  assert.deepEqual([...retainedSeasons(siblings, 'g', 1)], [5]);
  assert.equal(retainedSeasons(siblings, 'g', 2).size, 0);
  assert.equal(
    retainedSeasons([{ ...other, ignoreQuota: true }], 'g', 1).size,
    0
  );
});
