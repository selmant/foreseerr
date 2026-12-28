import { refusalReason } from '@app/utils/refusalReason';
import { AxiosError, type AxiosResponse } from 'axios';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';

const failure = (status: number, data?: unknown) =>
  new AxiosError('failed', undefined, undefined, undefined, {
    status,
    data,
  } as AxiosResponse);

describe('refusalReason', () => {
  it('is what the backend said when it refused', () => {
    const message = 'Both servers keep this title in the same folder.';
    assert.equal(refusalReason(failure(409, { message })), message);
  });

  it('is absent for other failures', () => {
    const message = 'Failed to delete media file';
    assert.equal(refusalReason(failure(500, { message })), undefined);
    for (const data of [undefined, '', {}, { message: '' }, { message: 1 }]) {
      assert.equal(refusalReason(failure(409, data)), undefined);
    }
    assert.equal(refusalReason(new AxiosError('no answer')), undefined);
    assert.equal(refusalReason(new Error('409')), undefined);
  });
});
