import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  prepareTraktDiscoverOptions,
  traktMediaType,
} from './traktDiscoverOptions';

describe('Trakt recommendation views', () => {
  it('defaults to the regular ranked feed only on the recommendations page', () => {
    assert.equal(traktMediaType(undefined, true), 'recommended');
    assert.equal(
      prepareTraktDiscoverOptions({}, [], 1, true).type,
      'recommended'
    );
    assert.equal(traktMediaType(undefined, false), 'all');
    assert.equal(traktMediaType('invalid', true), 'recommended');
    assert.equal(traktMediaType('recommended', false), 'all');
    assert.equal(
      prepareTraktDiscoverOptions({ type: 'upcoming' }).type,
      undefined
    );
  });

  it('keeps explicit All distinct from Upcoming and preserves account filters', () => {
    for (const type of [
      'recommended',
      'all',
      'movie',
      'tv',
      'anime',
      'upcoming',
    ]) {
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
