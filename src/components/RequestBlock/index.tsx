import Badge from '@app/components/Common/Badge';
import Button from '@app/components/Common/Button';
import CachedImage from '@app/components/Common/CachedImage';
import ConfirmButton from '@app/components/Common/ConfirmButton';
import Tooltip from '@app/components/Common/Tooltip';
import RequestModal from '@app/components/RequestModal';
import {
  RemovedEpisodesBadge,
  WatchAheadInactiveBadge,
} from '@app/components/WatchAheadBadges';
import {
  useRequestServiceLabel,
  useVersionName,
} from '@app/hooks/useLabelledServices';
import useRequestOverride from '@app/hooks/useRequestOverride';
import useToasts from '@app/hooks/useToasts';
import { useUser } from '@app/hooks/useUser';
import globalMessages from '@app/i18n/globalMessages';
import defineMessages from '@app/utils/defineMessages';
import { episodeRequestSummary } from '@app/utils/episodeRequests';
import { requestTarget } from '@app/utils/serviceRequestStatus';
import {
  CalendarIcon,
  CheckIcon,
  ChevronDownIcon,
  PencilIcon,
  TrashIcon,
  XMarkIcon,
} from '@heroicons/react/24/solid';
import { MediaRequestStatus } from '@shared/constants/media';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import axios from 'axios';
import { useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { mutate } from 'swr';

const messages = defineMessages('components.RequestBlock', {
  seasons: '{seasonCount, plural, one {Season} other {Seasons}}',
  episodes: '{episodeCount, plural, one {Episode} other {Episodes}}',
  requestoverrides: 'Request Overrides',
  requestoverridesversion: '{version} Request Overrides',
  server: 'Destination Server',
  profilechanged: 'Quality Profile',
  rootfolder: 'Root Folder',
  languageprofile: 'Language Profile',
  metadataLanguage: 'Metadata Language',
  requestdate: 'Request Date',
  requestedby: 'Requested By',
  lastmodifiedby: 'Last Modified By',
  approve: 'Approve Request',
  decline: 'Decline Request',
  edit: 'Edit Request',
  delete: 'Delete Request',
  deleteversion: 'Delete {version} Request',
  deleteHint: 'Removing this request leaves downloaded files in place.',
  failedmodify: 'Could not update this request. Try again.',
  scope: 'Requested content',
  seasonNumber: 'Season {seasonNumber}',
  viewEpisodes: 'View requested episodes ({count})',
  removedEpisode: 'Removed',
  watchAheadHint:
    'Keeps a buffer of {count} unwatched episodes requested as you watch in Jellyfin.',
});

/** What was chosen differently from the defaults of the request's server. */
const RequestOverrides = ({
  request,
  version,
}: {
  request: MediaRequest;
  /** Named when the entry has several versions. */
  version?: string;
}) => {
  const intl = useIntl();
  const { profile, rootFolder, server, languageProfile, metadataLanguage } =
    useRequestOverride(request);
  const overrides = [
    { label: messages.server, value: server },
    { label: messages.profilechanged, value: profile },
    { label: messages.rootfolder, value: rootFolder },
    { label: messages.languageprofile, value: languageProfile },
    { label: messages.metadataLanguage, value: metadataLanguage },
  ].filter((override) => override.value);

  if (overrides.length === 0) {
    return null;
  }

  return (
    <div>
      <h4 className="mb-2 text-sm font-medium text-gray-200">
        {version
          ? intl.formatMessage(messages.requestoverridesversion, { version })
          : intl.formatMessage(messages.requestoverrides)}
      </h4>
      <dl className="divide-y divide-gray-700 rounded-lg bg-gray-900/30 px-3 text-xs">
        {overrides.map(({ label, value }) => (
          <div
            key={label.id}
            className="flex flex-wrap justify-between gap-x-3 gap-y-1 py-2"
          >
            <dt className="font-medium text-gray-400">
              {intl.formatMessage(label)}
            </dt>
            <dd className="min-w-0 break-all text-gray-200">{value}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
};

interface RequestBlockProps {
  /** One request, or the requests of a group. */
  requests: MediaRequest[];
  onUpdate?: () => void;
}

const RequestBlock = ({ requests, onUpdate }: RequestBlockProps) => {
  const { user } = useUser();
  const intl = useIntl();
  const { addToast } = useToasts();
  const [isUpdating, setIsUpdating] = useState(false);
  const [showEditModal, setShowEditModal] = useState(false);
  const pending = requests.filter(
    (item) => item.status === MediaRequestStatus.PENDING
  );
  const request = pending.at(0) ?? requests[0];
  const isGroup = requests.length > 1;
  const serviceLabel = useRequestServiceLabel(request);
  const versionName = useVersionName(isGroup ? request.type : undefined);
  // The versions of a group can lack different seasons.
  const seasons = [
    ...new Map(
      requests
        .flatMap((item) => item.seasons ?? [])
        .map((season) => [season.seasonNumber, season])
    ).values(),
  ].sort((a, b) => a.seasonNumber - b.seasonNumber);

  const runAction = async (action: () => Promise<unknown>) => {
    setIsUpdating(true);
    try {
      await action();
      onUpdate?.();
      void mutate('/api/v1/request/count');
    } catch {
      addToast(intl.formatMessage(messages.failedmodify), {
        appearance: 'error',
        autoDismiss: true,
      });
    } finally {
      setIsUpdating(false);
    }
  };
  // The server applies it to every pending request of the group.
  const updateRequest = (type: 'approve' | 'decline') =>
    runAction(() => axios.post(`/api/v1/request/${request.id}/${type}`));
  const deleteRequest = (requestId: number) =>
    runAction(() => axios.delete(`/api/v1/request/${requestId}`));
  const episodes = [...(request.episodes ?? [])].sort(
    (a, b) =>
      a.seasonNumber - b.seasonNumber || a.episodeNumber - b.episodeNumber
  );
  const status = {
    [MediaRequestStatus.PENDING]: {
      message: globalMessages.pending,
      badgeType: 'warning',
    },
    [MediaRequestStatus.APPROVED]: {
      message: globalMessages.approved,
      badgeType: 'success',
    },
    [MediaRequestStatus.DECLINED]: {
      message: globalMessages.declined,
      badgeType: 'danger',
    },
    [MediaRequestStatus.FAILED]: {
      message: globalMessages.failed,
      badgeType: 'danger',
    },
    [MediaRequestStatus.COMPLETED]: {
      message: globalMessages.completed,
      badgeType: 'success',
    },
  } as const;
  return (
    <div className="block">
      <RequestModal
        show={showEditModal}
        tmdbId={request.media.tmdbId}
        type={request.type}
        is4k={request.is4k}
        editRequest={request}
        onCancel={() => setShowEditModal(false)}
        onComplete={() => {
          if (onUpdate) {
            onUpdate();
          }
          setShowEditModal(false);
        }}
      />
      <div className="space-y-4 px-4 py-4 text-gray-300" aria-busy={isUpdating}>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap gap-2">
            {request.is4k && <Badge badgeType="warning">4K</Badge>}
            {!isGroup && serviceLabel && <Badge>{serviceLabel}</Badge>}
            {requests.map((item) => {
              const currentStatus = status[item.status];
              const text =
                currentStatus && intl.formatMessage(currentStatus.message);
              return (
                currentStatus && (
                  <Badge key={item.id} badgeType={currentStatus.badgeType}>
                    {isGroup
                      ? intl.formatMessage(globalMessages.labelledstatus, {
                          label: versionName(requestTarget(item)),
                          status: text,
                        })
                      : text}
                  </Badge>
                )
              );
            })}
            <WatchAheadInactiveBadge request={request} />
          </div>
          <Tooltip
            content={intl.formatDate(request.createdAt, {
              dateStyle: 'long',
              timeStyle: 'short',
            })}
          >
            <span className="flex items-center gap-1.5 text-xs text-gray-400">
              <CalendarIcon aria-hidden="true" className="h-4 w-4 shrink-0" />
              {intl.formatDate(request.createdAt, {
                year: 'numeric',
                month: 'long',
                day: 'numeric',
              })}
            </span>
          </Tooltip>
        </div>
        <dl className="grid gap-2 text-sm sm:grid-cols-2">
          {[
            { label: messages.requestedby, person: request.requestedBy },
            { label: messages.lastmodifiedby, person: request.modifiedBy },
          ]
            .filter((row) => row.person)
            .map(
              ({ label, person }) =>
                person && (
                  <div key={label.id} className="min-w-0">
                    <dt className="text-xs text-gray-400">
                      {intl.formatMessage(label)}
                    </dt>
                    <dd>
                      <Link
                        to={
                          person.id === user?.id
                            ? '/profile'
                            : `/users/${person.id}`
                        }
                        className="flex min-h-11 items-center gap-2 rounded-md font-medium text-gray-100 hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-indigo-500"
                      >
                        <CachedImage
                          type="avatar"
                          src={person.avatar}
                          alt=""
                          className="h-6 w-6 shrink-0 rounded-full object-cover"
                          width={24}
                          height={24}
                        />
                        <span className="min-w-0 break-words">
                          {person.displayName}
                        </span>
                      </Link>
                    </dd>
                  </div>
                )
            )}
        </dl>
        {request.type === 'tv' &&
          (seasons.length > 0 ||
            episodes.length > 0 ||
            request.episodeSelectionType === 'watchAhead') && (
            <div className="space-y-2 rounded-lg border border-gray-700 bg-gray-900/30 p-3 text-sm">
              <h4 className="font-medium text-gray-200">
                {intl.formatMessage(messages.scope)}
              </h4>
              {seasons.length > 0 && (
                <div className="flex flex-wrap gap-2">
                  {seasons.map((season) => (
                    <Badge key={season.id}>
                      {season.seasonNumber === 0
                        ? intl.formatMessage(globalMessages.specials)
                        : intl.formatMessage(messages.seasonNumber, {
                            seasonNumber: season.seasonNumber,
                          })}
                    </Badge>
                  ))}
                </div>
              )}
              {(episodes.length > 0 ||
                request.episodeSelectionType === 'watchAhead') && (
                <div className="flex flex-wrap gap-2">
                  <Badge className="whitespace-normal">
                    {episodeRequestSummary(intl, {
                      episodes,
                      type: request.episodeSelectionType,
                      watchAheadCount: request.watchAheadCount,
                    })}
                  </Badge>
                  <RemovedEpisodesBadge episodes={episodes} />
                </div>
              )}
              {request.episodeSelectionType === 'watchAhead' && (
                <p className="text-xs leading-relaxed text-gray-400">
                  {intl.formatMessage(messages.watchAheadHint, {
                    count: request.watchAheadCount ?? 10,
                  })}
                </p>
              )}
              {episodes.length > 0 && (
                <details className="group">
                  <summary className="flex min-h-11 cursor-pointer items-center justify-between gap-2 rounded-md font-medium text-indigo-300 hover:text-indigo-200 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-indigo-500">
                    {intl.formatMessage(messages.viewEpisodes, {
                      count: episodes.length,
                    })}
                    <ChevronDownIcon
                      aria-hidden="true"
                      className="h-5 w-5 shrink-0 transition-transform group-open:rotate-180"
                    />
                  </summary>
                  <ul className="max-h-60 divide-y divide-gray-700 overflow-y-auto">
                    {episodes.map((episode) => (
                      <li
                        key={episode.id}
                        className="py-2 text-xs text-gray-300"
                      >
                        <span className="font-medium text-gray-100">
                          S{String(episode.seasonNumber).padStart(2, '0')}E
                          {String(episode.episodeNumber).padStart(2, '0')}
                        </span>
                        {episode.title && (
                          <span className="ml-1 break-words">
                            — {episode.title}
                          </span>
                        )}
                        {episode.unmonitoredAt && (
                          <Badge badgeType="warning" className="ml-2">
                            {intl.formatMessage(messages.removedEpisode)}
                          </Badge>
                        )}
                      </li>
                    ))}
                  </ul>
                </details>
              )}
            </div>
          )}
        {requests.map((item) => (
          <RequestOverrides
            key={item.id}
            request={item}
            version={isGroup ? versionName(requestTarget(item)) : undefined}
          />
        ))}
        {pending.length > 0 && (
          <div className="grid grid-cols-2 gap-2">
            <Button
              buttonType="success"
              className="min-h-11"
              onClick={() => void updateRequest('approve')}
              disabled={isUpdating}
            >
              <CheckIcon />
              <span>{intl.formatMessage(globalMessages.approve)}</span>
            </Button>
            <Button
              buttonType="danger"
              className="min-h-11"
              onClick={() => void updateRequest('decline')}
              disabled={isUpdating}
            >
              <XMarkIcon />
              <span>{intl.formatMessage(globalMessages.decline)}</span>
            </Button>
            <Button
              className="col-span-2 min-h-11"
              onClick={() => setShowEditModal(true)}
              disabled={isUpdating}
            >
              <PencilIcon />
              <span>{intl.formatMessage(messages.edit)}</span>
            </Button>
          </div>
        )}
        {pending.length < requests.length && (
          <div>
            <div className="space-y-2">
              {requests
                .filter((item) => item.status !== MediaRequestStatus.PENDING)
                .map((item) => (
                  <ConfirmButton
                    key={item.id}
                    className="min-h-11 w-full"
                    onClick={() => void deleteRequest(item.id)}
                    disabled={isUpdating}
                    confirmText={intl.formatMessage(globalMessages.areyousure)}
                  >
                    <TrashIcon />
                    <span>
                      {isGroup
                        ? intl.formatMessage(messages.deleteversion, {
                            version: versionName(requestTarget(item)),
                          })
                        : intl.formatMessage(messages.delete)}
                    </span>
                  </ConfirmButton>
                ))}
            </div>
            <p className="mt-2 text-xs text-gray-400">
              {intl.formatMessage(messages.deleteHint)}
            </p>
          </div>
        )}
      </div>
    </div>
  );
};

export default RequestBlock;
