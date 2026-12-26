import Badge from '@app/components/Common/Badge';
import StatusBadge from '@app/components/StatusBadge';
import useDeepLinks from '@app/hooks/useDeepLinks';
import useRequestedCopy from '@app/hooks/useRequestedCopy';
import globalMessages from '@app/i18n/globalMessages';
import { getRequestDownloadStatus } from '@app/utils/refreshIntervalHelper';
import { MediaRequestStatus, MediaStatus } from '@shared/constants/media';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import type { NonFunctionProperties } from '@shared/interfaces/api/common';

interface RequestStatusBadgeProps {
  request: NonFunctionProperties<MediaRequest>;
  title: string;
  /** Whether the title still exists, so that badges can link to it. */
  linked?: boolean;
  /** Name the version even when it is the standard one. */
  named?: boolean;
}

const RequestStatusBadge = ({
  request,
  title,
  linked = true,
  named = false,
}: RequestStatusBadgeProps) => {
  const copy = useRequestedCopy(request, named);
  const { mediaUrl: plexUrl, mediaUrl4k: plexUrl4k } = useDeepLinks({
    mediaUrl: request.media.mediaUrl,
    mediaUrl4k: request.media.mediaUrl4k,
    iOSPlexUrl: request.media.iOSPlexUrl,
    iOSPlexUrl4k: request.media.iOSPlexUrl4k,
  });
  const downloads = getRequestDownloadStatus(
    copy.downloadStatus,
    request.type === 'tv'
      ? {
          type: 'tv',
          seasons: request.seasons ?? [],
          episodes: request.episodes ?? [],
        }
      : { type: 'movie' }
  );
  const manageUrl = linked
    ? `/${request.type}/${request.media.tmdbId}?manage=1`
    : undefined;

  if (request.status === MediaRequestStatus.DECLINED) {
    return (
      <Badge badgeType="danger">
        {copy.statusText(globalMessages.declined)}
      </Badge>
    );
  }

  if (request.status === MediaRequestStatus.FAILED) {
    return (
      <Badge badgeType="danger" href={manageUrl}>
        {copy.statusText(globalMessages.failed)}
      </Badge>
    );
  }

  if (
    linked &&
    request.status === MediaRequestStatus.PENDING &&
    copy.status === MediaStatus.DELETED
  ) {
    return (
      <Badge badgeType="warning" href={manageUrl}>
        {copy.statusText(globalMessages.pending)}
      </Badge>
    );
  }

  return (
    <StatusBadge
      status={copy.status}
      label={copy.label}
      downloadItem={downloads}
      title={title}
      inProgress={downloads.length > 0}
      is4k={request.is4k}
      tmdbId={linked ? request.media.tmdbId : undefined}
      mediaType={request.type}
      plexUrl={
        request.isServiceRequest
          ? undefined
          : request.is4k
            ? plexUrl4k
            : plexUrl
      }
      jellyfinItemId={copy.jellyfinItemId}
      serviceUrl={copy.serviceUrl}
    />
  );
};

/** The status of each request in an entry of the request list. */
const RequestStatusBadges = ({
  requests,
  ...props
}: Pick<RequestStatusBadgeProps, 'title' | 'linked'> & {
  requests: RequestStatusBadgeProps['request'][];
}) =>
  requests.length > 1 ? (
    <div className="flex flex-wrap gap-1">
      {requests.map((request) => (
        <RequestStatusBadge
          key={request.id}
          request={request}
          named
          {...props}
        />
      ))}
    </div>
  ) : (
    requests.map((request) => (
      <RequestStatusBadge key={request.id} request={request} {...props} />
    ))
  );

export default RequestStatusBadges;
