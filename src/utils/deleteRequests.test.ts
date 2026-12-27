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

it('does not cancel only the selected request if group details fail', async () => {
  const calls: string[] = [];
  axios.defaults.adapter = async (config) => {
    calls.push(String(config.method));
    throw new Error('offline');
  };
  await assert.rejects(cancelPending(original, title), /offline/);
  assert.deepEqual(calls, ['get']);
});

it('retries only remaining pending siblings after a partial cancellation', async () => {
  const requests = [
    original,
    { ...original, id: 2 },
    { ...original, id: 3, status: MediaRequestStatus.APPROVED },
    { ...original, id: 4, requestGroup: 'b' },
  ];
  const deleted: string[] = [];
  let fail = true;
  axios.defaults.adapter = async (config) => {
    if (config.method === 'delete') {
      deleted.push(String(config.url));
      if (fail && config.url?.endsWith('/2')) throw missing;
    }
    return {
      config,
      status: 200,
      statusText: 'OK',
      headers: {},
      data: { mediaInfo: { requests } },
    };
  };
  await assert.rejects(cancelPending(original, title));
  requests.shift();
  fail = false;
  await cancelPending(original, title);
  assert.deepEqual(deleted, [
    '/api/v1/request/1',
    '/api/v1/request/2',
    '/api/v1/request/2',
  ]);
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
