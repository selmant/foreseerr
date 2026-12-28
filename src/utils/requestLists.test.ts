import { isRequestListKey } from '@app/utils/requestLists';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';

describe('the lists of requests', () => {
  it('include those of a user, as on the profile page', () => {
    for (const [key, expected] of [
      ['/api/v1/request?filter=all&take=10&sort=added&skip=0', true],
      ['/api/v1/user/12/requests?take=10&skip=0', true],
      ['/api/v1/request/count', false],
      ['/api/v1/request/5', false],
      ['/api/v1/user/12/quota', false],
      ['/api/v1/user?take=10', false],
      [undefined, false],
    ] as const) {
      assert.equal(isRequestListKey(key), expected, `${key}`);
    }
  });
});
