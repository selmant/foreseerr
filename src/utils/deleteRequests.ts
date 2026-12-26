import axios from 'axios';

/**
 * Delete the requests of an entry. One that is already gone is no failure,
 * so an attempt that broke off halfway can be repeated.
 */
export const deleteRequests = async (requestIds: number[]): Promise<void> => {
  for (const id of requestIds) {
    try {
      await axios.delete(`/api/v1/request/${id}`);
    } catch (e) {
      if (!axios.isAxiosError(e) || e.response?.status !== 404) {
        throw e;
      }
    }
  }
};
