import Spinner from '@app/assets/spinner.svg';
import Badge from '@app/components/Common/Badge';
import Button from '@app/components/Common/Button';
import CachedImage from '@app/components/Common/CachedImage';
import ConfirmButton from '@app/components/Common/ConfirmButton';
import RequestModal from '@app/components/RequestModal';
import RequestStatusBadges from '@app/components/RequestStatusBadges';
import {
  RemovedEpisodesBadge,
  WatchAheadInactiveBadge,
} from '@app/components/WatchAheadBadges';
import useLabelledServices, {
  useVersionName,
} from '@app/hooks/useLabelledServices';
import useToasts from '@app/hooks/useToasts';
import { Permission, useUser } from '@app/hooks/useUser';
import globalMessages from '@app/i18n/globalMessages';
import defineMessages from '@app/utils/defineMessages';
import { cancelPending, deleteRequests } from '@app/utils/deleteRequests';
import { episodeRequestSummary } from '@app/utils/episodeRequests';
import { refreshIntervalHelper } from '@app/utils/refreshIntervalHelper';
import {
  entryRequests,
  requestedSeasons,
  requestTarget,
} from '@app/utils/serviceRequestStatus';
import {
  ArrowPathIcon,
  CheckIcon,
  PencilIcon,
  TrashIcon,
  XMarkIcon,
} from '@heroicons/react/24/solid';
import { MediaRequestStatus } from '@shared/constants/media';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import type { NonFunctionProperties } from '@shared/interfaces/api/common';
import type { RequestResultsResponse } from '@shared/interfaces/api/requestInterfaces';
import type { MovieDetails } from '@shared/models/Movie';
import type { TvDetails } from '@shared/models/Tv';
import axios from 'axios';
import { useEffect, useState } from 'react';
import { useInView } from 'react-intersection-observer';
import { FormattedRelativeTime, useIntl } from 'react-intl';
import { Link } from 'react-router';
import useSWR, { mutate } from 'swr';
import RequestActionsMenu from './ActionsMenu';

const messages = defineMessages('components.RequestList.RequestItem', {
  seasons: '{seasonCount, plural, one {Season} other {Seasons}}',
  episodes: '{episodeCount, plural, one {Episode} other {Episodes}}',
  failedretry: 'Something went wrong while retrying the request.',
  failedmodify: 'Something went wrong while modifying the request.',
  requested: 'Requested',
  requesteddate: 'Requested',
  modified: 'Modified',
  modifieduserdate: '{date} by {user}',
  mediaerror: '{mediaType} Not Found',
  editrequest: 'Edit Request',
  deleterequest: 'Delete Request',
  cancelRequest: 'Cancel Request',
  tmdbid: 'TMDB ID',
  tvdbid: 'TheTVDB ID',
  unknowntitle: 'Unknown Title',
  removearr: 'Remove from {arr}',
  removemediaerror: 'Something went wrong while removing the media.',
  profileName: 'Profile',
});

const isMovie = (movie: MovieDetails | TvDetails): movie is MovieDetails => {
  return (movie as MovieDetails).title !== undefined;
};

interface RequestItemErrorProps {
  /** What the entry stands for; without any, nothing is known about it. */
  requests: NonFunctionProperties<MediaRequest>[];
  revalidateList: () => void;
}

const RequestItemError = ({
  requests,
  revalidateList,
}: RequestItemErrorProps) => {
  const requestData = requests.at(0);
  const intl = useIntl();
  const { hasPermission } = useUser();

  const deleteRequest = async () => {
    await axios.delete(`/api/v1/media/${requestData?.media.id}`);
    revalidateList();
    mutate('/api/v1/request/count');
  };

  return (
    <div className="flex h-64 w-full flex-col justify-center rounded-xl bg-gray-800 py-4 text-gray-400 shadow-md ring-1 ring-red-500 xl:min-h-28 xl:flex-row">
      <div className="flex w-full flex-col justify-between overflow-hidden sm:flex-row">
        <div className="flex w-full flex-col justify-center overflow-hidden pl-4 pr-4 sm:pr-0 xl:w-7/12 2xl:w-2/3">
          <div className="flex text-lg font-bold text-white xl:text-xl">
            {intl.formatMessage(messages.mediaerror, {
              mediaType: intl.formatMessage(
                requestData?.type
                  ? requestData?.type === 'movie'
                    ? globalMessages.movie
                    : globalMessages.tvshow
                  : globalMessages.request
              ),
            })}
          </div>
          {requestData && hasPermission(Permission.MANAGE_REQUESTS) && (
            <>
              <div className="card-field">
                <span className="card-field-name">
                  {intl.formatMessage(messages.tmdbid)}
                </span>
                <span className="flex truncate text-sm text-gray-300">
                  {requestData.media.tmdbId}
                </span>
              </div>
              {requestData.media.tvdbId && (
                <div className="card-field">
                  <span className="card-field-name">
                    {intl.formatMessage(messages.tvdbid)}
                  </span>
                  <span className="flex truncate text-sm text-gray-300">
                    {requestData?.media.tvdbId}
                  </span>
                </div>
              )}
            </>
          )}
        </div>
        <div className="ml-4 mt-4 flex w-full flex-col justify-center overflow-hidden pr-4 text-sm sm:ml-2 sm:mt-0 xl:flex-1 xl:pr-0">
          {requestData && (
            <>
              <div className="card-field">
                <span className="card-field-name">
                  {intl.formatMessage(globalMessages.status)}
                </span>
                <RequestStatusBadges
                  requests={requests}
                  title={intl.formatMessage(messages.unknowntitle)}
                  linked={false}
                />
              </div>
              <div className="card-field">
                {hasPermission(
                  [Permission.MANAGE_REQUESTS, Permission.REQUEST_VIEW],
                  { type: 'or' }
                ) ? (
                  <>
                    <span className="card-field-name">
                      {intl.formatMessage(messages.requested)}
                    </span>
                    <span className="flex truncate text-sm text-gray-300">
                      {intl.formatMessage(messages.modifieduserdate, {
                        date: (
                          <FormattedRelativeTime
                            value={Math.floor(
                              (new Date(requestData.createdAt).getTime() -
                                Date.now()) /
                                1000
                            )}
                            updateIntervalInSeconds={1}
                            numeric="auto"
                          />
                        ),
                        user: (
                          <Link
                            to={`/users/${requestData.requestedBy.id}`}
                            className="group flex items-center truncate"
                          >
                            <span className="avatar-sm ml-1.5">
                              <CachedImage
                                type="avatar"
                                src={requestData.requestedBy.avatar}
                                alt=""
                                className="avatar-sm object-cover"
                                width={20}
                                height={20}
                              />
                            </span>
                            <span className="truncate text-sm group-hover:underline">
                              {requestData.requestedBy.displayName}
                            </span>
                          </Link>
                        ),
                      })}
                    </span>
                  </>
                ) : (
                  <>
                    <span className="card-field-name">
                      {intl.formatMessage(messages.requesteddate)}
                    </span>
                    <span className="flex truncate text-sm text-gray-300">
                      <FormattedRelativeTime
                        value={Math.floor(
                          (new Date(requestData.createdAt).getTime() -
                            Date.now()) /
                            1000
                        )}
                        updateIntervalInSeconds={1}
                        numeric="auto"
                      />
                    </span>
                  </>
                )}
              </div>
              {requestData.modifiedBy && (
                <div className="card-field">
                  <span className="card-field-name">
                    {intl.formatMessage(messages.modified)}
                  </span>
                  <span className="flex truncate text-sm text-gray-300">
                    {intl.formatMessage(messages.modifieduserdate, {
                      date: (
                        <FormattedRelativeTime
                          value={Math.floor(
                            (new Date(requestData.updatedAt).getTime() -
                              Date.now()) /
                              1000
                          )}
                          updateIntervalInSeconds={1}
                          numeric="auto"
                        />
                      ),
                      user: (
                        <Link
                          to={`/users/${requestData.modifiedBy.id}`}
                          className="group flex items-center truncate"
                        >
                          <span className="avatar-sm ml-1.5">
                            <CachedImage
                              type="avatar"
                              src={requestData.modifiedBy.avatar}
                              alt=""
                              className="avatar-sm object-cover"
                              width={20}
                              height={20}
                            />
                          </span>
                          <span className="truncate text-sm group-hover:underline">
                            {requestData.modifiedBy.displayName}
                          </span>
                        </Link>
                      ),
                    })}
                  </span>
                </div>
              )}
            </>
          )}
        </div>
      </div>
      <div className="z-10 mt-4 flex w-full flex-col justify-center pl-4 pr-4 xl:mt-0 xl:w-96 xl:items-end xl:pl-0">
        {hasPermission(Permission.MANAGE_REQUESTS) && requestData?.media.id && (
          <Button
            className="min-h-11 w-full"
            buttonType="danger"
            onClick={() => deleteRequest()}
          >
            <TrashIcon />
            <span>{intl.formatMessage(messages.deleterequest)}</span>
          </Button>
        )}
      </div>
    </div>
  );
};

interface RequestItemProps {
  request: RequestResultsResponse['results'][number];
  revalidateList: () => void;
}

const RequestItem = ({ request, revalidateList }: RequestItemProps) => {
  const { ref, inView } = useInView({
    triggerOnce: true,
  });
  const { addToast } = useToasts();
  const intl = useIntl();
  const { user, hasPermission } = useUser();
  const [showEditModal, setShowEditModal] = useState(false);
  const url =
    request.type === 'movie'
      ? `/api/v1/movie/${request.media.tmdbId}`
      : `/api/v1/tv/${request.media.tmdbId}`;
  const { data: title, error } = useSWR<MovieDetails | TvDetails>(
    inView ? url : null
  );
  const { data: requestData, mutate: revalidate } = useSWR<
    NonFunctionProperties<MediaRequest>
  >(`/api/v1/request/${request.id}`, {
    fallbackData: request,
    // The list already brought this row; only a download needs polling.
    revalidateOnMount: false,
    revalidateOnFocus: false,
    revalidateOnReconnect: false,
    // Only the grouped list includes sibling statuses and retry actions.
    onSuccess: () => {
      if (request.versions && request.versions.length > 1) revalidateList();
    },
    refreshInterval: refreshIntervalHelper(
      {
        downloadStatus: request.media.downloadStatus,
        downloadStatus4k: request.media.downloadStatus4k,
        serviceStatuses: request.media.serviceStatuses,
      },
      15000
    ),
  });

  useEffect(() => {
    void revalidate(request, false);
  }, [request, revalidate]);

  const [isRetrying, setRetrying] = useState(false);
  const [updatingType, setUpdatingType] = useState<
    'approve' | 'decline' | null
  >(null);

  const requests = requestData
    ? entryRequests(requestData, request.versions)
    : [];
  const pending = requests.filter(
    (item) => item.status === MediaRequestStatus.PENDING
  );
  const failed = requests.filter(
    (item) => item.status === MediaRequestStatus.FAILED
  );
  const isGroup = requests.length > 1;
  const seasons = requestedSeasons(requests);
  const isLabelled = requests.some((item) => item.isServiceRequest);
  const versionName = useVersionName(isLabelled ? request.type : undefined);
  const labelledServices = useLabelledServices(
    isLabelled ? request.type : undefined
  );

  const modifyRequest = async (type: 'approve' | 'decline') => {
    setUpdatingType(type);
    try {
      // The server applies it to every pending request of the group.
      await axios.post(`/api/v1/request/${pending[0].id}/${type}`);
      void mutate(url);
      revalidate();
      revalidateList();
      mutate('/api/v1/request/count');
    } catch {
      addToast(intl.formatMessage(messages.failedmodify), {
        autoDismiss: true,
        appearance: 'error',
      });
    } finally {
      setUpdatingType(null);
    }
  };

  const withdraw = async () => {
    try {
      if (pending[0]) await cancelPending(pending[0], url);
    } catch {
      addToast(intl.formatMessage(messages.failedmodify), {
        appearance: 'error',
        autoDismiss: true,
      });
    } finally {
      revalidateList();
    }
  };

  const deleteMediaFile = async (item: (typeof requests)[number]) => {
    if (item.media) {
      try {
        await axios.delete(
          `/api/v1/media/${item.media.id}/file?${
            item.isServiceRequest
              ? `serviceId=${item.serverId}`
              : `is4k=${item.is4k}`
          }`
        );
      } catch (e) {
        if (!axios.isAxiosError(e) || e.response?.status !== 404) {
          throw e;
        }
      }
      void mutate(url);
      revalidateList();
    }
  };

  const retryRequest = async (requestId: number) => {
    setRetrying(true);

    try {
      const result = await axios.post(`/api/v1/request/${requestId}/retry`);
      if (requestId === request.id) {
        revalidate(result.data);
      }
      void mutate(url);
      revalidateList();
    } catch {
      addToast(intl.formatMessage(messages.failedretry), {
        autoDismiss: true,
        appearance: 'error',
      });
    } finally {
      setRetrying(false);
    }
  };

  if (!title && !error) {
    return (
      <div
        className={`h-64 w-full ${inView ? 'animate-pulse' : ''} rounded-xl bg-gray-800 xl:h-28`}
        ref={ref}
      />
    );
  }

  if (!title || !requestData) {
    return (
      <RequestItemError requests={requests} revalidateList={revalidateList} />
    );
  }

  return (
    <>
      <RequestModal
        show={showEditModal}
        tmdbId={request.media.tmdbId}
        type={request.type}
        is4k={request.is4k}
        editRequest={pending.at(0) ?? request}
        onCancel={() => setShowEditModal(false)}
        onComplete={() => {
          void mutate(url);
          revalidateList();
          setShowEditModal(false);
        }}
      />
      <div className="relative flex w-full flex-col justify-between overflow-hidden rounded-xl bg-gray-800 py-2 text-gray-400 shadow-md ring-1 ring-gray-700 xl:min-h-28 xl:flex-row">
        {title.backdropPath && (
          <div className="absolute inset-0 z-0 w-full bg-cover bg-center xl:w-2/3">
            <CachedImage
              type="tmdb"
              src={`https://image.tmdb.org/t/p/w1920_and_h800_multi_faces/${title.backdropPath}`}
              alt=""
              style={{ width: '100%', height: '100%', objectFit: 'cover' }}
              fill
            />
            <div
              className="absolute inset-0"
              style={{
                backgroundImage:
                  'linear-gradient(90deg, rgba(17, 24, 39, 0.82) 0%, rgba(31, 41, 55, 0.98) 100%)',
              }}
            />
          </div>
        )}
        <div className="relative flex w-full flex-col justify-between overflow-hidden sm:flex-row">
          <div className="relative z-10 flex w-full items-center overflow-hidden pl-4 pr-4 sm:pr-0 xl:w-7/12 2xl:w-2/3">
            <Link
              to={
                requestData.type === 'movie'
                  ? `/movie/${requestData.media.tmdbId}`
                  : `/tv/${requestData.media.tmdbId}`
              }
              className="relative h-auto w-12 flex-shrink-0 scale-100 transform-gpu overflow-hidden rounded-md transition duration-300 hover:scale-105"
            >
              <CachedImage
                type="tmdb"
                src={
                  title.posterPath
                    ? `https://image.tmdb.org/t/p/w600_and_h900_bestv2${title.posterPath}`
                    : '/images/seerr_poster_not_found.png'
                }
                alt=""
                sizes="100vw"
                style={{ width: '100%', height: 'auto', objectFit: 'cover' }}
                width={600}
                height={900}
              />
            </Link>
            <div className="flex flex-col justify-center overflow-hidden pl-2 xl:pl-4">
              <div className="pt-0.5 text-xs font-medium text-white sm:pt-1">
                {(isMovie(title)
                  ? title.releaseDate
                  : title.firstAirDate
                )?.slice(0, 4)}
              </div>
              <Link
                to={
                  requestData.type === 'movie'
                    ? `/movie/${requestData.media.tmdbId}`
                    : `/tv/${requestData.media.tmdbId}`
                }
                className="mr-2 min-w-0 break-words text-lg font-bold text-white hover:underline xl:text-xl"
              >
                {isMovie(title) ? title.title : title.name}
              </Link>
              {!isMovie(title) && seasons.length > 0 && (
                <div className="card-field">
                  <span className="card-field-name">
                    {intl.formatMessage(messages.seasons, {
                      seasonCount: seasons.length,
                    })}
                  </span>
                  <div className="flex flex-wrap gap-1">
                    {seasons.map((season) => (
                      <span key={`season-${season.id}`} className="mr-2">
                        <Badge>
                          {season.seasonNumber === 0
                            ? intl.formatMessage(globalMessages.specials)
                            : season.seasonNumber}
                        </Badge>
                      </span>
                    ))}
                  </div>
                </div>
              )}
              {!isMovie(title) &&
                ((request.episodes?.length ?? 0) > 0 ||
                  request.episodeSelectionType === 'watchAhead') && (
                  <div className="card-field">
                    <span className="card-field-name">
                      {intl.formatMessage(messages.episodes, {
                        episodeCount: request.episodes?.length ?? 0,
                      })}
                    </span>
                    <Badge>
                      {episodeRequestSummary(intl, {
                        episodes: request.episodes,
                        type: request.episodeSelectionType,
                        watchAheadCount: request.watchAheadCount,
                      })}
                    </Badge>
                    <RemovedEpisodesBadge
                      episodes={requestData.episodes}
                      className="ml-2"
                    />
                  </div>
                )}
            </div>
          </div>
          <div className="z-10 ml-4 mt-4 flex w-full flex-col justify-center gap-1 overflow-hidden pr-4 text-sm sm:ml-2 sm:mt-0 xl:flex-1 xl:pr-0">
            <div className="card-field">
              <span className="card-field-name">
                {intl.formatMessage(globalMessages.status)}
              </span>
              <RequestStatusBadges
                requests={requests}
                title={isMovie(title) ? title.title : title.name}
                titleRequests={title.mediaInfo?.requests}
              />
              <WatchAheadInactiveBadge request={requestData} className="ml-2" />
            </div>
            <div className="card-field">
              {hasPermission(
                [Permission.MANAGE_REQUESTS, Permission.REQUEST_VIEW],
                { type: 'or' }
              ) ? (
                <>
                  <span className="card-field-name">
                    {intl.formatMessage(messages.requested)}
                  </span>
                  <span className="flex truncate text-sm text-gray-300">
                    {intl.formatMessage(messages.modifieduserdate, {
                      date: (
                        <FormattedRelativeTime
                          value={Math.floor(
                            (new Date(requestData.createdAt).getTime() -
                              Date.now()) /
                              1000
                          )}
                          updateIntervalInSeconds={1}
                          numeric="auto"
                        />
                      ),
                      user: (
                        <Link
                          to={`/users/${requestData.requestedBy.id}`}
                          className="group flex items-center truncate"
                        >
                          <span className="avatar-sm ml-1.5">
                            <CachedImage
                              type="avatar"
                              src={requestData.requestedBy.avatar}
                              alt=""
                              className="avatar-sm object-cover"
                              width={20}
                              height={20}
                            />
                          </span>
                          <span className="truncate text-sm font-semibold group-hover:text-white group-hover:underline">
                            {requestData.requestedBy.displayName}
                          </span>
                        </Link>
                      ),
                    })}
                  </span>
                </>
              ) : (
                <>
                  <span className="card-field-name">
                    {intl.formatMessage(messages.requesteddate)}
                  </span>
                  <span className="flex truncate text-sm text-gray-300">
                    <FormattedRelativeTime
                      value={Math.floor(
                        (new Date(requestData.createdAt).getTime() -
                          Date.now()) /
                          1000
                      )}
                      updateIntervalInSeconds={1}
                      numeric="auto"
                    />
                  </span>
                </>
              )}
            </div>
            {requestData.modifiedBy && (
              <div className="card-field">
                <span className="card-field-name">
                  {intl.formatMessage(messages.modified)}
                </span>
                <span className="flex truncate text-sm text-gray-300">
                  {intl.formatMessage(messages.modifieduserdate, {
                    date: (
                      <FormattedRelativeTime
                        value={Math.floor(
                          (new Date(requestData.updatedAt).getTime() -
                            Date.now()) /
                            1000
                        )}
                        updateIntervalInSeconds={1}
                        numeric="auto"
                      />
                    ),
                    user: (
                      <Link
                        to={`/users/${requestData.modifiedBy.id}`}
                        className="group flex items-center truncate"
                      >
                        <span className="avatar-sm ml-1.5">
                          <CachedImage
                            type="avatar"
                            src={requestData.modifiedBy.avatar}
                            alt=""
                            className="avatar-sm object-cover"
                            width={20}
                            height={20}
                          />
                        </span>
                        <span className="truncate text-sm font-semibold group-hover:text-white group-hover:underline">
                          {requestData.modifiedBy.displayName}
                        </span>
                      </Link>
                    ),
                  })}
                </span>
              </div>
            )}
            {request.profileName && (
              <div className="card-field">
                <span className="card-field-name">
                  {intl.formatMessage(messages.profileName)}
                </span>
                <span className="flex truncate text-sm text-gray-300">
                  {request.profileName}
                </span>
              </div>
            )}
          </div>
        </div>
        <div className="z-10 mt-4 flex w-full flex-col justify-center space-y-2 pl-4 pr-4 xl:mt-0 xl:w-72 xl:items-end xl:pl-0">
          {hasPermission(Permission.MANAGE_REQUESTS) &&
            failed.map((item) => (
              <Button
                key={`retry-${item.id}`}
                className="min-h-11 w-full"
                buttonType="primary"
                disabled={isRetrying}
                onClick={() => retryRequest(item.id)}
              >
                <ArrowPathIcon
                  className={isRetrying ? 'animate-spin' : ''}
                  style={{ animationDirection: 'reverse' }}
                />
                <span>
                  {isRetrying
                    ? intl.formatMessage(globalMessages.retrying)
                    : isGroup
                      ? intl.formatMessage(globalMessages.retryversion, {
                          version: versionName(requestTarget(item)),
                        })
                      : intl.formatMessage(globalMessages.retry)}
                </span>
              </Button>
            ))}
          {pending.length < requests.length &&
            hasPermission(Permission.MANAGE_REQUESTS) && (
              <RequestActionsMenu
                title={isMovie(title) ? title.title : title.name}
                mediaType={request.type}
                tmdbId={request.media.tmdbId}
                requests={requests
                  .filter((item) => item.status !== MediaRequestStatus.PENDING)
                  .map((item) => ({
                    id: item.id,
                    version: isGroup
                      ? versionName(requestTarget(item))
                      : undefined,
                    serviceLabel: item.isServiceRequest
                      ? versionName(requestTarget(item))
                      : undefined,
                    onDelete: () =>
                      deleteRequests([item.id], url).finally(() =>
                        revalidateList()
                      ),
                    // `canRemove` is about the request the entry holds.
                    onRemove:
                      (!item.isServiceRequest ||
                        hasPermission(Permission.ADMIN)) &&
                      (item.id === request.id
                        ? request.canRemove
                        : labelledServices.some(
                            (server) => server.id === item.serverId
                          ))
                        ? () => deleteMediaFile(item)
                        : undefined,
                  }))}
              />
            )}
          {pending.length > 0 && hasPermission(Permission.MANAGE_REQUESTS) && (
            <div className="flex w-full flex-row space-x-2">
              <span className="min-h-11 w-full">
                <Button
                  className="min-h-11 w-full"
                  buttonType="success"
                  onClick={() => modifyRequest('approve')}
                  disabled={updatingType !== null}
                >
                  {updatingType === 'approve' ? <Spinner /> : <CheckIcon />}
                  <span>{intl.formatMessage(globalMessages.approve)}</span>
                </Button>
              </span>
              <span className="min-h-11 w-full">
                <Button
                  className="min-h-11 w-full"
                  buttonType="danger"
                  onClick={() => modifyRequest('decline')}
                  disabled={updatingType !== null}
                >
                  {updatingType === 'decline' ? <Spinner /> : <XMarkIcon />}
                  <span>{intl.formatMessage(globalMessages.decline)}</span>
                </Button>
              </span>
            </div>
          )}
          {pending.length > 0 &&
            (hasPermission(Permission.MANAGE_REQUESTS) ||
              (requestData.requestedBy.id === user?.id &&
                (requestData.type === 'tv' ||
                  hasPermission(Permission.REQUEST_ADVANCED)))) && (
              <span className="min-h-11 w-full">
                <Button
                  className="min-h-11 w-full"
                  buttonType="primary"
                  onClick={() => setShowEditModal(true)}
                  disabled={updatingType !== null}
                >
                  <PencilIcon />
                  <span>{intl.formatMessage(messages.editrequest)}</span>
                </Button>
              </span>
            )}
          {pending.length > 0 &&
            !hasPermission(Permission.MANAGE_REQUESTS) &&
            requestData.requestedBy.id === user?.id && (
              <ConfirmButton
                onClick={withdraw}
                confirmText={intl.formatMessage(globalMessages.areyousure)}
                className="min-h-11 w-full"
              >
                <XMarkIcon />
                <span>{intl.formatMessage(messages.cancelRequest)}</span>
              </ConfirmButton>
            )}
        </div>
      </div>
    </>
  );
};

export default RequestItem;
