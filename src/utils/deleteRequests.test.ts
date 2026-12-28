import { MediaRequestStatus } from '@shared/constants/media';
import axios from 'axios';
import assert from 'node:assert/strict';
import { afterEach, it } from 'node:test';
import { cancelPending, deleteRequests } from './deleteRequests';

const adapter = axios.defaults.adapter;
afterEach(() => {
  axios.defaults.adapter = adapter;
});
const title = '/api/v1/movie/42';
const original = {
  id: 1,
  requestGroup: 'a',
  status: MediaRequestStatus.PENDING,
};
const missing = { isAxiosError: true, response: { status: 404 } };

it('withdraws a pending group in one call without requiring title metadata', async () => {
  const calls: string[] = [];
  axios.defaults.adapter = async (config) => {
    calls.push(config.method + ' ' + config.url);
    return { config, headers: {}, data: null, status: 204, statusText: 'OK' };
  };
  await cancelPending(original, title);
  assert.deepEqual(calls, ['delete /api/v1/request/1?pendingGroup=true']);
});
it('propagates approval conflicts without falling back to individual deletion', async () => {
  const calls: string[] = [];
  axios.defaults.adapter = async (config) => {
    calls.push(String(config.method));
    throw new Error('already approved');
  };
  await assert.rejects(cancelPending(original, title), /already approved/);
  assert.deepEqual(calls, ['delete']);
});
it('accepts an absent request only after verifying the DELETE 404', async () => {
  const calls: string[] = [];
  axios.defaults.adapter = async (config) => {
    calls.push(String(config.method));
    throw missing;
  };
  await deleteRequests([1], title);
  assert.deepEqual(calls, ['delete', 'get']);
});
