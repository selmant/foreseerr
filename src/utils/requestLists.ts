import { mutate } from 'swr';

/** Whether this is the cache key of a list of requests: all, or a user's. */
export const isRequestListKey = (key: unknown): boolean =>
  typeof key === 'string' &&
  /^\/api\/v1\/(request|user\/\d+\/requests)\?/.test(key);

/**
 * Load the lists of requests on screen again. Only they know the status of
 * the other requests of a group.
 */
export const refreshRequestLists = () => mutate(isRequestListKey);
