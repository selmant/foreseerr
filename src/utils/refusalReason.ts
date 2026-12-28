import axios from 'axios';

/**
 * Why the backend refused to remove one of several versions, in its own
 * words: that depends on the files the servers keep, and trying again doesn't
 * help. Undefined for any other failure.
 */
export const refusalReason = (error: unknown): string | undefined => {
  if (!axios.isAxiosError(error) || error.response?.status !== 409) {
    return undefined;
  }
  const message: unknown = error.response.data?.message;
  return typeof message === 'string' && message ? message : undefined;
};
