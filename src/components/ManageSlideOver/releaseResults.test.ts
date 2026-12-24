import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { filterReleaseResults, missingInSeasons } from './releaseResults';
import type { Episode, Release } from './servarrTypes';

const release = (token: string, overrides: Partial<Release> = {}): Release => ({
  token,
  title: `Series.${token}`,
  quality: '1080p',
  size: 100,
  ageHours: 5,
  indexer: 'Example',
  protocol: 'torrent',
  rejections: [],
  rejected: false,
  downloadAllowed: true,
  ...overrides,
});

describe('release result comparison', () => {
  it('keeps service order and does not mutate the supplied releases', () => {
    const results = [release('b', { size: 200 }), release('a')];
    assert.deepEqual(
      filterReleaseResults(results, '', false, 'default').map((r) => r.token),
      ['b', 'a']
    );
    assert.deepEqual(
      filterReleaseResults(results, '', false, 'smallest').map((r) => r.token),
      ['a', 'b']
    );
    assert.equal(results[0].token, 'b');
  });
  it('searches title, quality, indexer and protocol without case sensitivity', () => {
    const results = [
      release('a', { quality: '2160p', indexer: 'Media Index' }),
      release('b'),
    ];
    assert.equal(
      filterReleaseResults(results, '  MEDIA INDEX  ', false, 'default')[0]
        .token,
      'a'
    );
    assert.equal(
      filterReleaseResults(results, '2160p', false, 'default').length,
      1
    );
    assert.equal(
      filterReleaseResults(results, 'TORRENT', false, 'default').length,
      2
    );
    assert.equal(
      filterReleaseResults(results, 'series.a', false, 'default').length,
      1
    );
  });
  it('shows only allowed downloads without rejections when ready is selected', () => {
    const results = [
      release('ready'),
      release('rejected', { rejected: true }),
      release('blocked', { downloadAllowed: false }),
    ];
    assert.deepEqual(
      filterReleaseResults(results, '', true, 'default').map((r) => r.token),
      ['ready']
    );
    assert.equal(filterReleaseResults(results, '', false, 'default').length, 3);
  });
  it('sorts by age or seeders, keeping unknown seeder counts last', () => {
    const results = [
      release('unknown'),
      release('old', { seeders: 10, ageHours: 10 }),
      release('new', { seeders: 0, ageHours: 1 }),
    ];
    assert.deepEqual(
      filterReleaseResults(results, '', false, 'newest').map((r) => r.token),
      ['new', 'unknown', 'old']
    );
    assert.deepEqual(
      filterReleaseResults(results, '', false, 'seeders').map((r) => r.token),
      ['old', 'new', 'unknown']
    );
  });
});

describe('multi-season pack coverage', () => {
  const episode = (
    id: number,
    seasonNumber: number,
    hasFile: boolean,
    airDateUtc?: string
  ): Episode => ({
    id,
    seasonNumber,
    episodeNumber: id,
    title: `E${id}`,
    hasFile,
    monitored: true,
    airDateUtc,
  });
  const now = Date.parse('2026-12-07T00:00:00Z');
  const episodes = [
    episode(1, 1, true, '2025-01-01T00:00:00Z'),
    episode(2, 1, false, '2025-01-08T00:00:00Z'),
    episode(3, 2, false, '2026-01-01T00:00:00Z'),
    episode(4, 2, false, '2027-01-01T00:00:00Z'),
    episode(5, 2, false),
    episode(6, 3, false, '2026-02-01T00:00:00Z'),
  ];

  it('counts aired episodes without a file in the pack seasons', () => {
    assert.equal(missingInSeasons(episodes, [1, 2], now), 2);
    assert.equal(missingInSeasons(episodes, [1, 3], now), 2);
  });

  it('counts nothing for seasons already complete', () => {
    assert.equal(missingInSeasons([episodes[0]], [1, 2], now), 0);
  });

  it('needs the pack seasons', () => {
    assert.equal(missingInSeasons(episodes, undefined, now), undefined);
    assert.equal(missingInSeasons(episodes, [1], now), undefined);
  });
});
