import { refreshRequestLists } from '@app/utils/requestLists';
import { MediaRequestStatus } from '@shared/constants/media';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import axios from 'axios';
import { mutate } from 'swr';

const notFound = (e: unknown) =>
  axios.isAxiosError(e) && e.response?.status === 404;

export const deleteRequests = async (
  requestIds: number[],
  titleKey: string
): Promise<void> => {
  try {
    for (const id of requestIds) {
      const url = `/api/v1/request/${id}`;
      try {
        await axios.delete(url);
      } catch (e) {
        if (!notFound(e)) throw e;
        // DELETE also returns 404 when the removal transaction rolls back.
        try {
          await axios.get(url);
        } catch (check) {
          if (notFound(check)) continue;
          throw check;
        }
        throw e;
      }
    }
  } finally {
    // A later failure doesn't roll back earlier successful deletions.
    void refreshRequestLists();
    void mutate('/api/v1/request/count');
    void mutate(titleKey);
    for (const id of requestIds) void mutate(`/api/v1/request/${id}`);
  }
};

type PendingRequest = Pick<MediaRequest, 'id' | 'status' | 'requestGroup'>;

export const cancelPending = async (
  request: PendingRequest,
  titleKey: string
) => {
  if (!request.requestGroup) return deleteRequests([request.id], titleKey);
  // Never infer group membership from an incomplete or stale edit dialog.
  const { data } = await axios.get<{
    mediaInfo?: { requests?: PendingRequest[] };
  }>(titleKey);
  const pending = data.mediaInfo?.requests?.filter(
    (item) =>
      item.requestGroup === request.requestGroup &&
      item.status === MediaRequestStatus.PENDING
  );
  if (!pending?.length) throw new Error('No pending group found');
  return deleteRequests(
    pending.map((item) => item.id),
    titleKey
  );
};
