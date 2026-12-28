import BlocklistBlock from '@app/components/BlocklistBlock';
import Button from '@app/components/Common/Button';
import CachedImage from '@app/components/Common/CachedImage';
import ConfirmButton from '@app/components/Common/ConfirmButton';
import SlideOver from '@app/components/Common/SlideOver';
import Tooltip from '@app/components/Common/Tooltip';
import DownloadBlock from '@app/components/DownloadBlock';
import IssueBlock from '@app/components/IssueBlock';
import ServarrManagement from '@app/components/ManageSlideOver/ServarrManagement';
import RequestBlock from '@app/components/RequestBlock';
import useLabelledServices from '@app/hooks/useLabelledServices';
import useSettings from '@app/hooks/useSettings';
import useToasts from '@app/hooks/useToasts';
import { Permission, useUser } from '@app/hooks/useUser';
import globalMessages from '@app/i18n/globalMessages';
import defineMessages from '@app/utils/defineMessages';
import { groupDownloads } from '@app/utils/downloadGroups';
import { refusalReason } from '@app/utils/refusalReason';
import { groupRequests, slotDownloads } from '@app/utils/serviceRequestStatus';
import { Bars4Icon, ServerIcon } from '@heroicons/react/24/outline';
import {
  CheckCircleIcon,
  DocumentMinusIcon,
  TrashIcon,
} from '@heroicons/react/24/solid';
import { IssueStatus } from '@shared/constants/issue';
import {
  MediaRequestStatus,
  MediaStatus,
  MediaType,
} from '@shared/constants/media';
import { MediaServerType } from '@shared/constants/server';
import type { MediaWatchDataResponse } from '@shared/interfaces/api/mediaInterfaces';
import type { RadarrSettings, SonarrSettings } from '@shared/lib/settings';
import type { MovieDetails } from '@shared/models/Movie';
import type { TvDetails } from '@shared/models/Tv';
import axios from 'axios';
import { useId } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import useSWR from 'swr';

import type { JSX } from 'react';

const messages = defineMessages('components.ManageSlideOver', {
  manageModalTitle: 'Manage {mediaType}',
  manageModalIssues: 'Open Issues',
  manageModalRequests: 'Requests',
  manageModalMedia: 'Media',
  manageModalMedia4k: '4K Media',
  manageModalServiceMedia: '{label} Media',
  manageModalAdvanced: 'Advanced',
  manageModalNoRequests: 'No requests.',
  manageModalClearMedia: 'Clear Data',
  manageModalClearMediaWarning:
    '* This will irreversibly remove all data for this {mediaType}, including any requests. If this item exists in your {mediaServerName} library, the media information will be recreated during the next scan.',
  manageModalRemoveMediaWarning:
    '* This will irreversibly remove this {mediaType} from {arr}, including all files.',
  openarr: 'Open in {arr}',
  removearr: 'Remove from {arr}',
  openarr4k: 'Open in 4K {arr}',
  removearr4k: 'Remove from 4K {arr}',
  clearmediadataerror: 'Something went wrong while clearing the media data.',
  removemediaerror: 'Something went wrong while removing the media.',
  downloadstatus: 'Downloads',
  markavailable: 'Mark as Available',
  mark4kavailable: 'Mark as Available in 4K',
  markallseasonsavailable: 'Mark All Seasons as Available',
  markallseasons4kavailable: 'Mark All Seasons as Available in 4K',
  opentautulli: 'Open in Tautulli',
  plays:
    '<strong>{playCount, number}</strong> {playCount, plural, one {play} other {plays}}',
  pastdays: 'Past {days, number} Days',
  alltime: 'All Time',
  playedby: 'Played By',
  movie: 'movie',
  tvshow: 'series',
  sectionNavigation: 'Management sections',
  downloadsAndImport: 'Downloads & import',
  advancedDescription:
    'Override availability or clear Foreseerr records. These actions affect how this title appears to users.',
});

const isMovie = (movie: MovieDetails | TvDetails): movie is MovieDetails => {
  return (movie as MovieDetails).title !== undefined;
};

interface ManageSlideOverProps {
  // mediaType: 'movie' | 'tv';
  show?: boolean;
  onClose: () => void;
  revalidate: () => void;
}

interface ManageSlideOverMovieProps extends ManageSlideOverProps {
  mediaType: 'movie';
  data: MovieDetails;
}

interface ManageSlideOverTvProps extends ManageSlideOverProps {
  mediaType: 'tv';
  data: TvDetails;
}

const ManageSlideOver = ({
  show,
  mediaType,
  onClose,
  data,
  revalidate,
}: ManageSlideOverMovieProps | ManageSlideOverTvProps) => {
  const { user: currentUser, hasPermission } = useUser();
  const intl = useIntl();
  const { addToast } = useToasts();
  const settings = useSettings();
  const labelledServices = useLabelledServices(mediaType);
  const panelId = useId();
  const sectionId = (name: string) => `${panelId}-${name}`;
  const { data: watchData } = useSWR<MediaWatchDataResponse>(
    settings.currentSettings.mediaServerType === MediaServerType.PLEX &&
      data.mediaInfo &&
      hasPermission(Permission.ADMIN)
      ? `/api/v1/media/${data.mediaInfo.id}/watch_data`
      : null
  );
  const { data: radarrData } = useSWR<RadarrSettings[]>(
    hasPermission(Permission.ADMIN) ? '/api/v1/settings/radarr' : null
  );
  const { data: sonarrData } = useSWR<SonarrSettings[]>(
    hasPermission(Permission.ADMIN) ? '/api/v1/settings/sonarr' : null
  );

  const deleteMedia = async () => {
    if (data.mediaInfo) {
      try {
        await axios.delete(`/api/v1/media/${data.mediaInfo.id}`);
        revalidate();
        onClose();
      } catch {
        addToast(intl.formatMessage(messages.clearmediadataerror), {
          appearance: 'error',
          autoDismiss: true,
        });
      }
    }
  };

  const deleteMediaFile = async (query: string) => {
    if (data.mediaInfo) {
      try {
        await axios.delete(`/api/v1/media/${data.mediaInfo.id}/file?${query}`);
      } catch (e) {
        if (!axios.isAxiosError(e) || e.response?.status !== 404) {
          const reason =
            labelledServices.length > 0 ? refusalReason(e) : undefined;
          addToast(reason ?? intl.formatMessage(messages.removemediaerror), {
            appearance: 'error',
            autoDismiss: !reason,
          });
          revalidate();
          return;
        }
      }
      revalidate();
      onClose();
    }
  };

  const isDefaultService = () => {
    if (data.mediaInfo) {
      if (data.mediaInfo.mediaType === MediaType.MOVIE) {
        return (
          radarrData?.find(
            (radarr) =>
              radarr.isDefault && radarr.id === data.mediaInfo?.serviceId
          ) !== undefined
        );
      } else {
        return (
          sonarrData?.find(
            (sonarr) =>
              sonarr.isDefault && sonarr.id === data.mediaInfo?.serviceId
          ) !== undefined
        );
      }
    }
    return false;
  };

  const isDefault4kService = () => {
    if (data.mediaInfo) {
      if (data.mediaInfo.mediaType === MediaType.MOVIE) {
        return (
          radarrData?.find(
            (radarr) =>
              radarr.isDefault &&
              radarr.is4k &&
              radarr.id === data.mediaInfo?.serviceId4k
          ) !== undefined
        );
      } else {
        return (
          sonarrData?.find(
            (sonarr) =>
              sonarr.isDefault &&
              sonarr.is4k &&
              sonarr.id === data.mediaInfo?.serviceId4k
          ) !== undefined
        );
      }
    }
    return false;
  };

  const markAvailable = async (is4k = false) => {
    if (data.mediaInfo) {
      await axios.post(`/api/v1/media/${data.mediaInfo?.id}/available`, {
        is4k,
        ...(mediaType === 'tv' && {
          seasons: data.seasons.filter((season) => season.seasonNumber !== 0),
        }),
      });
      revalidate();
    }
  };

  const requests =
    data.mediaInfo?.requests?.filter(
      (request) => request.status !== MediaRequestStatus.DECLINED
    ) ?? [];

  const openIssues =
    data.mediaInfo?.issues?.filter(
      (issue) => issue.status === IssueStatus.OPEN
    ) ?? [];
  const hasServarr =
    hasPermission(Permission.MANAGE_REQUESTS) &&
    Boolean(
      data.mediaInfo &&
      ((data.mediaInfo.serviceId != null &&
        data.mediaInfo.externalServiceId != null) ||
        (data.mediaInfo.serviceId4k != null &&
          data.mediaInfo.externalServiceId4k != null))
    );
  const serviceDownloads = labelledServices
    .map(({ id, buttonLabel }) => ({
      id,
      label: buttonLabel,
      downloads: slotDownloads(data.mediaInfo, id),
    }))
    .filter(({ downloads }) => downloads.length > 0);
  const hasDownloads =
    serviceDownloads.length > 0 ||
    (data.mediaInfo?.downloadStatus?.length ?? 0) > 0 ||
    (data.mediaInfo?.downloadStatus4k?.length ?? 0) > 0;
  const hasIssues =
    hasPermission([Permission.MANAGE_ISSUES, Permission.VIEW_ISSUES], {
      type: 'or',
    }) && openIssues.length > 0;
  const hasMedia =
    hasPermission(Permission.ADMIN) &&
    Boolean(
      data.mediaInfo?.serviceUrl ||
      data.mediaInfo?.tautulliUrl ||
      watchData?.data
    );
  const has4kMedia =
    hasPermission(Permission.ADMIN) &&
    Boolean(
      data.mediaInfo?.serviceUrl4k ||
      data.mediaInfo?.tautulliUrl4k ||
      watchData?.data4k
    );
  const serviceMedia = hasPermission(Permission.ADMIN)
    ? labelledServices.flatMap(({ id, buttonLabel }) => {
        const entry = data.mediaInfo?.serviceStatuses?.find(
          ({ serviceId }) => serviceId === id
        );
        const isPresent =
          entry &&
          entry.status !== MediaStatus.UNKNOWN &&
          entry.status !== MediaStatus.DELETED;
        return entry?.serviceUrl || isPresent
          ? [{ id, label: buttonLabel, serviceUrl: entry?.serviceUrl }]
          : [];
      })
    : [];
  const hasAdvanced =
    hasPermission(Permission.ADMIN) &&
    Boolean(
      data.mediaInfo && data.mediaInfo.status !== MediaStatus.BLOCKLISTED
    );
  const sections = [
    {
      name: 'servarr',
      label: messages.downloadsAndImport,
      visible: hasServarr,
    },
    {
      name: 'downloads',
      label: messages.downloadstatus,
      visible: hasDownloads,
    },
    { name: 'issues', label: messages.manageModalIssues, visible: hasIssues },
    {
      name: 'requests',
      label: messages.manageModalRequests,
      visible: requests.length > 0,
    },
    {
      name: 'blocklist',
      label: globalMessages.blocklist,
      visible: data.mediaInfo?.status === MediaStatus.BLOCKLISTED,
    },
    { name: 'media', label: messages.manageModalMedia, visible: hasMedia },
    {
      name: 'media4k',
      label: messages.manageModalMedia4k,
      visible: has4kMedia,
    },
    ...serviceMedia.map(({ id, label }) => ({
      name: `service-${id}`,
      label: messages.manageModalServiceMedia,
      values: { label },
      visible: true,
    })),
    {
      name: 'advanced',
      label: messages.manageModalAdvanced,
      visible: hasAdvanced,
    },
  ].filter((section) => section.visible);

  const styledPlayCount = (playCount: number): JSX.Element => {
    return (
      <>
        {intl.formatMessage(messages.plays, {
          playCount,
          strong: (msg: React.ReactNode) => (
            <strong className="text-2xl font-semibold">{msg}</strong>
          ),
        })}
      </>
    );
  };

  return (
    <SlideOver
      maxWidth="xl"
      show={show}
      title={intl.formatMessage(messages.manageModalTitle, {
        mediaType: intl.formatMessage(
          mediaType === 'movie' ? globalMessages.movie : globalMessages.tvshow
        ),
      })}
      onClose={() => onClose()}
      subText={isMovie(data) ? data.title : data.name}
      navigation={
        sections.length > 1 ? (
          <nav
            aria-label={intl.formatMessage(messages.sectionNavigation)}
            className="flex flex-wrap gap-1 pt-3"
          >
            {sections.map((section) => (
              <button
                key={section.name}
                type="button"
                className="min-h-11 rounded-lg border border-gray-700 bg-gray-900/50 px-3 text-xs font-medium text-gray-300 hover:bg-gray-700 hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-indigo-500"
                onClick={() => {
                  const heading = document.getElementById(
                    sectionId(section.name)
                  );
                  heading?.scrollIntoView({ block: 'start' });
                  heading?.focus({ preventScroll: true });
                }}
              >
                {intl.formatMessage(
                  section.label,
                  'values' in section ? section.values : undefined
                )}
              </button>
            ))}
          </nav>
        ) : undefined
      }
    >
      <div className="space-y-6">
        {hasServarr && data.mediaInfo && (
          <ServarrManagement
            headingId={sectionId('servarr')}
            mediaId={data.mediaInfo.id}
            mediaType={mediaType}
            hasStandardMapping={
              data.mediaInfo.serviceId != null &&
              data.mediaInfo.externalServiceId != null
            }
            has4kMapping={
              data.mediaInfo.serviceId4k != null &&
              data.mediaInfo.externalServiceId4k != null
            }
            onChanged={revalidate}
            showStandardLink={
              !(hasPermission(Permission.ADMIN) && data.mediaInfo.serviceUrl)
            }
            show4kLink={
              !(hasPermission(Permission.ADMIN) && data.mediaInfo.serviceUrl4k)
            }
          />
        )}
        {hasDownloads && (
          <div>
            <h3
              id={sectionId('downloads')}
              tabIndex={-1}
              className="mb-2 text-xl font-bold focus:outline-none"
            >
              {intl.formatMessage(messages.downloadstatus)}
            </h3>
            <div className="overflow-hidden rounded-md border border-gray-700 shadow">
              <ul>
                {groupDownloads(data.mediaInfo?.downloadStatus).map(
                  (download, index) => (
                    <Tooltip
                      key={`dl-status-${download.item.externalId}-${index}`}
                      content={download.item.title}
                    >
                      <li className="border-b border-gray-700 last:border-b-0">
                        <DownloadBlock
                          downloadItem={download.item}
                          items={download.items}
                        />
                      </li>
                    </Tooltip>
                  )
                )}
                {groupDownloads(data.mediaInfo?.downloadStatus4k).map(
                  (download, index) => (
                    <Tooltip
                      key={`dl-status-4k-${download.item.externalId}-${index}`}
                      content={download.item.title}
                    >
                      <li className="border-b border-gray-700 last:border-b-0">
                        <DownloadBlock
                          downloadItem={download.item}
                          items={download.items}
                          is4k
                        />
                      </li>
                    </Tooltip>
                  )
                )}
                {serviceDownloads.flatMap(({ id, label, downloads }) =>
                  groupDownloads(downloads).map((download, index) => (
                    <Tooltip
                      key={`dl-status-${id}-${download.item.externalId}-${index}`}
                      content={download.item.title}
                    >
                      <li className="border-b border-gray-700 last:border-b-0">
                        <DownloadBlock
                          downloadItem={download.item}
                          items={download.items}
                          label={label}
                        />
                      </li>
                    </Tooltip>
                  ))
                )}
              </ul>
            </div>
          </div>
        )}
        {hasIssues && (
          <div>
            <h3
              id={sectionId('issues')}
              tabIndex={-1}
              className="mb-2 text-xl font-bold focus:outline-none"
            >
              {intl.formatMessage(messages.manageModalIssues)}
            </h3>
            <div className="overflow-hidden rounded-md border border-gray-700 shadow">
              <ul>
                {openIssues.map((issue) => (
                  <li
                    key={`manage-issue-${issue.id}`}
                    className="border-b border-gray-700 last:border-b-0"
                  >
                    <IssueBlock issue={issue} />
                  </li>
                ))}
              </ul>
            </div>
          </div>
        )}
        {requests.length > 0 && (
          <div>
            <h3
              id={sectionId('requests')}
              tabIndex={-1}
              className="mb-2 text-xl font-bold focus:outline-none"
            >
              {intl.formatMessage(messages.manageModalRequests)}
            </h3>
            <div className="overflow-hidden rounded-md border border-gray-700 shadow">
              <ul>
                {groupRequests(requests).map((entry) => (
                  <li
                    key={`manage-request-${entry[0].id}`}
                    className="border-b border-gray-700 last:border-b-0"
                  >
                    <RequestBlock
                      requests={entry}
                      onUpdate={() => revalidate()}
                    />
                  </li>
                ))}
              </ul>
            </div>
          </div>
        )}
        {data.mediaInfo?.status === MediaStatus.BLOCKLISTED && (
          <div>
            <h3
              id={sectionId('blocklist')}
              tabIndex={-1}
              className="mb-2 text-xl font-bold focus:outline-none"
            >
              {intl.formatMessage(globalMessages.blocklist)}
            </h3>
            <div className="overflow-hidden rounded-md border border-gray-700 shadow">
              <BlocklistBlock
                tmdbId={data.mediaInfo.tmdbId}
                mediaType={data.mediaInfo.mediaType}
                onUpdate={() => revalidate()}
                onDelete={() => onClose()}
              />
            </div>
          </div>
        )}
        {hasMedia && (
          <div>
            <h3
              id={sectionId('media')}
              tabIndex={-1}
              className="mb-2 text-xl font-bold focus:outline-none"
            >
              {intl.formatMessage(messages.manageModalMedia)}
            </h3>
            <div className="space-y-2">
              {(watchData?.data || data.mediaInfo?.tautulliUrl) && (
                <div>
                  {!!watchData?.data && (
                    <div
                      className={`grid grid-cols-1 divide-y divide-gray-700 overflow-hidden border-gray-700 text-sm text-gray-300 shadow ${
                        data.mediaInfo?.tautulliUrl
                          ? 'rounded-t-md border-x border-t'
                          : 'rounded-md border'
                      }`}
                    >
                      <div className="grid grid-cols-3 divide-x divide-gray-700">
                        <div className="px-4 py-3">
                          <div className="font-bold">
                            {intl.formatMessage(messages.pastdays, {
                              days: 7,
                            })}
                          </div>
                          <div className="text-white">
                            {styledPlayCount(watchData.data.playCount7Days)}
                          </div>
                        </div>
                        <div className="px-4 py-3">
                          <div className="font-bold">
                            {intl.formatMessage(messages.pastdays, {
                              days: 30,
                            })}
                          </div>
                          <div className="text-white">
                            {styledPlayCount(watchData.data.playCount30Days)}
                          </div>
                        </div>
                        <div className="px-4 py-3">
                          <div className="font-bold">
                            {intl.formatMessage(messages.alltime)}
                          </div>
                          <div className="text-white">
                            {styledPlayCount(watchData.data.playCount)}
                          </div>
                        </div>
                      </div>
                      {!!watchData.data.users.length && (
                        <div className="flex flex-row space-x-2 px-4 pb-2 pt-3">
                          <span className="shrink-0 font-bold leading-8">
                            {intl.formatMessage(messages.playedby)}
                          </span>
                          <span className="flex flex-row flex-wrap">
                            {watchData.data.users.map((user) => (
                              <Link
                                to={
                                  currentUser?.id === user.id
                                    ? '/profile'
                                    : `/users/${user.id}`
                                }
                                key={`watch-user-${user.id}`}
                                className="z-0 -mr-2 mb-1 shrink-0 hover:z-50"
                              >
                                <Tooltip
                                  key={`watch-user-${user.id}`}
                                  content={user.displayName}
                                >
                                  <CachedImage
                                    type="avatar"
                                    src={user.avatar}
                                    alt={user.displayName}
                                    className="h-8 w-8 scale-100 transform-gpu rounded-full object-cover ring-1 ring-gray-500 transition duration-300 hover:scale-105"
                                    width={32}
                                    height={32}
                                  />
                                </Tooltip>
                              </Link>
                            ))}
                          </span>
                        </div>
                      )}
                    </div>
                  )}
                  {data.mediaInfo?.tautulliUrl && (
                    <a
                      href={data.mediaInfo.tautulliUrl}
                      target="_blank"
                      rel="noreferrer"
                    >
                      <Button
                        buttonType="ghost"
                        className={`min-h-11 w-full ${
                          watchData?.data ? 'rounded-t-none' : ''
                        }`}
                      >
                        <Bars4Icon />
                        <span>{intl.formatMessage(messages.opentautulli)}</span>
                      </Button>
                    </a>
                  )}
                </div>
              )}
              {data.mediaInfo?.serviceUrl && (
                <a
                  href={data?.mediaInfo?.serviceUrl}
                  target="_blank"
                  rel="noreferrer"
                  className="block"
                >
                  <Button buttonType="ghost" className="min-h-11 w-full">
                    <ServerIcon />
                    <span>
                      {intl.formatMessage(messages.openarr, {
                        arr: mediaType === 'movie' ? 'Radarr' : 'Sonarr',
                      })}
                    </span>
                  </Button>
                </a>
              )}

              {hasPermission(Permission.ADMIN) &&
                data?.mediaInfo?.serviceUrl &&
                isDefaultService() && (
                  <div>
                    <ConfirmButton
                      onClick={() => deleteMediaFile('is4k=false')}
                      confirmText={intl.formatMessage(
                        globalMessages.areyousure
                      )}
                      className="min-h-11 w-full"
                    >
                      <TrashIcon />
                      <span>
                        {intl.formatMessage(messages.removearr, {
                          arr: mediaType === 'movie' ? 'Radarr' : 'Sonarr',
                        })}
                      </span>
                    </ConfirmButton>
                    <div className="mt-1 text-xs text-gray-400">
                      {intl.formatMessage(
                        messages.manageModalRemoveMediaWarning,
                        {
                          mediaType: intl.formatMessage(
                            mediaType === 'movie'
                              ? messages.movie
                              : messages.tvshow
                          ),
                          arr: mediaType === 'movie' ? 'Radarr' : 'Sonarr',
                        }
                      )}
                    </div>
                  </div>
                )}
            </div>
          </div>
        )}
        {has4kMedia && (
          <div>
            <h3
              id={sectionId('media4k')}
              tabIndex={-1}
              className="mb-2 text-xl font-bold focus:outline-none"
            >
              {intl.formatMessage(messages.manageModalMedia4k)}
            </h3>
            <div className="space-y-2">
              {(watchData?.data4k || data.mediaInfo?.tautulliUrl4k) && (
                <div>
                  {watchData?.data4k && (
                    <div
                      className={`grid grid-cols-1 divide-y divide-gray-700 overflow-hidden border-gray-700 text-sm text-gray-300 shadow ${
                        data.mediaInfo?.tautulliUrl4k
                          ? 'rounded-t-md border-x border-t'
                          : 'rounded-md border'
                      }`}
                    >
                      <div className="grid grid-cols-3 divide-x divide-gray-700">
                        <div className="px-4 py-3">
                          <div className="font-bold">
                            {intl.formatMessage(messages.pastdays, {
                              days: 7,
                            })}
                          </div>
                          <div className="text-white">
                            {styledPlayCount(watchData.data4k.playCount7Days)}
                          </div>
                        </div>
                        <div className="px-4 py-3">
                          <div className="font-bold">
                            {intl.formatMessage(messages.pastdays, {
                              days: 30,
                            })}
                          </div>
                          <div className="text-white">
                            {styledPlayCount(watchData.data4k.playCount30Days)}
                          </div>
                        </div>
                        <div className="px-4 py-3">
                          <div className="font-bold">
                            {intl.formatMessage(messages.alltime)}
                          </div>
                          <div className="text-white">
                            {styledPlayCount(watchData.data4k.playCount)}
                          </div>
                        </div>
                      </div>
                      {!!watchData.data4k.users.length && (
                        <div className="flex flex-row space-x-2 px-4 pb-2 pt-3">
                          <span className="shrink-0 font-bold leading-8">
                            {intl.formatMessage(messages.playedby)}
                          </span>
                          <span className="flex flex-row flex-wrap">
                            {watchData.data4k.users.map((user) => (
                              <Link
                                to={
                                  currentUser?.id === user.id
                                    ? '/profile'
                                    : `/users/${user.id}`
                                }
                                key={`watch-user-${user.id}`}
                                className="z-0 -mr-2 mb-1 shrink-0 hover:z-50"
                              >
                                <Tooltip
                                  key={`watch-user-${user.id}`}
                                  content={user.displayName}
                                >
                                  <CachedImage
                                    type="avatar"
                                    src={user.avatar}
                                    alt={user.displayName}
                                    className="h-8 w-8 scale-100 transform-gpu rounded-full object-cover ring-1 ring-gray-500 transition duration-300 hover:scale-105"
                                    width={32}
                                    height={32}
                                  />
                                </Tooltip>
                              </Link>
                            ))}
                          </span>
                        </div>
                      )}
                    </div>
                  )}
                  {data.mediaInfo?.tautulliUrl4k && (
                    <a
                      href={data.mediaInfo.tautulliUrl4k}
                      target="_blank"
                      rel="noreferrer"
                    >
                      <Button
                        buttonType="ghost"
                        className={`min-h-11 w-full ${
                          watchData?.data4k ? 'rounded-t-none' : ''
                        }`}
                      >
                        <Bars4Icon />
                        <span>{intl.formatMessage(messages.opentautulli)}</span>
                      </Button>
                    </a>
                  )}
                </div>
              )}
              {data?.mediaInfo?.serviceUrl4k && (
                <>
                  <a
                    href={data?.mediaInfo?.serviceUrl4k}
                    target="_blank"
                    rel="noreferrer"
                    className="block"
                  >
                    <Button buttonType="ghost" className="min-h-11 w-full">
                      <ServerIcon />
                      <span>
                        {intl.formatMessage(messages.openarr4k, {
                          arr: mediaType === 'movie' ? 'Radarr' : 'Sonarr',
                        })}
                      </span>
                    </Button>
                  </a>
                  {isDefault4kService() && (
                    <div>
                      <ConfirmButton
                        onClick={() => deleteMediaFile('is4k=true')}
                        confirmText={intl.formatMessage(
                          globalMessages.areyousure
                        )}
                        className="min-h-11 w-full"
                      >
                        <TrashIcon />
                        <span>
                          {intl.formatMessage(messages.removearr4k, {
                            arr: mediaType === 'movie' ? 'Radarr' : 'Sonarr',
                          })}
                        </span>
                      </ConfirmButton>
                      <div className="mt-1 text-xs text-gray-400">
                        {intl.formatMessage(
                          messages.manageModalRemoveMediaWarning,
                          {
                            mediaType: intl.formatMessage(
                              mediaType === 'movie'
                                ? messages.movie
                                : messages.tvshow
                            ),
                            arr: mediaType === 'movie' ? 'Radarr' : 'Sonarr',
                          }
                        )}
                      </div>
                    </div>
                  )}
                </>
              )}
            </div>
          </div>
        )}
        {serviceMedia.map(({ id, label, serviceUrl }) => (
          <div key={`manage-service-${id}`}>
            <h3
              id={sectionId(`service-${id}`)}
              tabIndex={-1}
              className="mb-2 text-xl font-bold focus:outline-none"
            >
              {intl.formatMessage(messages.manageModalServiceMedia, { label })}
            </h3>
            <div className="space-y-2">
              {serviceUrl && (
                <a
                  href={serviceUrl}
                  target="_blank"
                  rel="noreferrer"
                  className="block"
                >
                  <Button buttonType="ghost" className="min-h-11 w-full">
                    <ServerIcon />
                    <span>
                      {intl.formatMessage(messages.openarr, {
                        arr: mediaType === 'movie' ? 'Radarr' : 'Sonarr',
                      })}
                    </span>
                  </Button>
                </a>
              )}
              <div>
                <ConfirmButton
                  onClick={() => deleteMediaFile(`serviceId=${id}`)}
                  confirmText={intl.formatMessage(globalMessages.areyousure)}
                  className="min-h-11 w-full"
                >
                  <TrashIcon />
                  <span>
                    {intl.formatMessage(messages.removearr, { arr: label })}
                  </span>
                </ConfirmButton>
                <div className="mt-1 text-xs text-gray-400">
                  {intl.formatMessage(messages.manageModalRemoveMediaWarning, {
                    mediaType: intl.formatMessage(
                      mediaType === 'movie' ? messages.movie : messages.tvshow
                    ),
                    arr: label,
                  })}
                </div>
              </div>
            </div>
          </div>
        ))}
        {hasAdvanced && data.mediaInfo && (
          <div>
            <h3
              id={sectionId('advanced')}
              tabIndex={-1}
              className="mb-2 text-xl font-bold focus:outline-none"
            >
              {intl.formatMessage(messages.manageModalAdvanced)}
            </h3>
            <p className="mb-3 text-sm text-gray-400">
              {intl.formatMessage(messages.advancedDescription)}
            </p>
            <div className="space-y-2">
              {data?.mediaInfo.status !== MediaStatus.AVAILABLE && (
                <Button
                  onClick={() => markAvailable()}
                  className="min-h-11 w-full"
                  buttonType="success"
                >
                  <CheckCircleIcon />
                  <span>
                    {intl.formatMessage(
                      mediaType === 'movie'
                        ? messages.markavailable
                        : messages.markallseasonsavailable
                    )}
                  </span>
                </Button>
              )}
              {data?.mediaInfo.status4k !== MediaStatus.AVAILABLE &&
                settings.currentSettings.series4kEnabled && (
                  <Button
                    onClick={() => markAvailable(true)}
                    className="min-h-11 w-full"
                    buttonType="success"
                  >
                    <CheckCircleIcon />
                    <span>
                      {intl.formatMessage(
                        mediaType === 'movie'
                          ? messages.mark4kavailable
                          : messages.markallseasons4kavailable
                      )}
                    </span>
                  </Button>
                )}
              <div>
                <ConfirmButton
                  onClick={() => deleteMedia()}
                  confirmText={intl.formatMessage(globalMessages.areyousure)}
                  className="min-h-11 w-full"
                >
                  <DocumentMinusIcon />
                  <span>
                    {intl.formatMessage(messages.manageModalClearMedia)}
                  </span>
                </ConfirmButton>
                <div className="mt-2 text-xs text-gray-400">
                  {intl.formatMessage(messages.manageModalClearMediaWarning, {
                    mediaType: intl.formatMessage(
                      mediaType === 'movie' ? messages.movie : messages.tvshow
                    ),
                    mediaServerName:
                      settings.currentSettings.mediaServerType ===
                      MediaServerType.EMBY
                        ? 'Emby'
                        : settings.currentSettings.mediaServerType ===
                            MediaServerType.PLEX
                          ? 'Plex'
                          : 'Jellyfin',
                  })}
                </div>
              </div>
            </div>
          </div>
        )}
      </div>
    </SlideOver>
  );
};

export default ManageSlideOver;
