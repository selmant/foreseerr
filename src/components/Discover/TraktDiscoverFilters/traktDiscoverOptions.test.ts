import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  prepareTraktDiscoverOptions,
  traktMediaType,
} from './traktDiscoverOptions';

describe('Trakt recommendation views', () => {
  it('defaults to upcoming only on the personalized recommendations page', () => {
    assert.equal(traktMediaType(undefined, true), 'upcoming');
    assert.equal(prepareTraktDiscoverOptions({}, [], 1, true).type, 'upcoming');
    assert.equal(traktMediaType(undefined, false), 'all');
    assert.equal(
      prepareTraktDiscoverOptions({ type: 'upcoming' }).type,
      undefined
    );
  });

  it('keeps explicit All distinct from Upcoming and preserves account filters', () => {
    for (const type of ['upcoming', 'all', 'movie', 'tv', 'anime']) {
      const query = {
        type,
        ignoreWatchlisted: 'true',
        ignoreCollected: 'false',
      };
      assert.equal(traktMediaType(type, true), type);
      assert.deepEqual(prepareTraktDiscoverOptions(query, [], 1, true), query);
    }
  });
});
