import useRequestTargets from '@app/hooks/useRequestTargets';
import { useVersionName } from '@app/hooks/useLabelledServices';
import {
  additionalTargets,
  versionStatus,
  requestedSeasons,
  slotDownloads,
} from '@app/utils/serviceRequestStatus';
import { useIntl } from 'react-intl';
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

const RequestStatusBadges = ({
  requests,
  titleRequests,
  ...props
}: Pick<RequestStatusBadgeProps, 'title' | 'linked'> & {
  requests: RequestStatusBadgeProps['request'][];
  titleRequests?: MediaRequest[];
}) => {
  const first = requests[0];
  const targets = useRequestTargets(first?.type ?? 'movie');
  const extra = additionalTargets(requests, targets);
  const versionName = useVersionName(extra.length ? first.type : undefined);
  const intl = useIntl();
  const named = requests.length + extra.length > 1;
  const badges = requests.map((request) => (
    <RequestStatusBadge
      key={request.id}
      request={request}
      named={named}
      {...props}
    />
  ));
  if (!named) return badges;
  const media = { ...first.media, requests: titleRequests };
  const seasons = requestedSeasons(requests);
  const numbers = [
    ...new Set(
      [...seasons, ...(first.episodes ?? [])].map((item) => item.seasonNumber)
    ),
  ];
  return (
    <div className="flex min-w-0 flex-wrap gap-1">
      {badges}
      {extra.map((target) => {
        const label = versionName(target);
        if (!label) return null;
        const downloads = getRequestDownloadStatus(
          target === 'standard'
            ? media.downloadStatus
            : slotDownloads(media, target),
          first.type === 'tv'
            ? { type: 'tv', seasons, episodes: first.episodes ?? [] }
            : { type: 'movie' }
        );
        const status = versionStatus(media, target, numbers);
        if (
          !downloads.length &&
          (status === MediaStatus.UNKNOWN || status === MediaStatus.PROCESSING)
        ) {
          return (
            <Badge key={'copy-' + target}>
              {intl.formatMessage(globalMessages.labelledstatus, {
                label,
                status: intl.formatMessage(
                  status === MediaStatus.UNKNOWN
                    ? globalMessages.unavailable
                    : globalMessages.waitingForDownload
                ),
              })}
            </Badge>
          );
        }
        return (
          <StatusBadge
            key={'copy-' + target}
            label={label}
            status={downloads.length ? MediaStatus.PROCESSING : status}
            downloadItem={downloads}
            inProgress={downloads.length > 0}
            title={props.title}
            mediaType={first.type}
          />
        );
      })}
    </div>
  );
};

export default RequestStatusBadges;
