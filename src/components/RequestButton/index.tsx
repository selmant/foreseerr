import ButtonWithDropdown from '@app/components/Common/ButtonWithDropdown';
import RequestModal from '@app/components/RequestModal';
import { useVersionName } from '@app/hooks/useLabelledServices';
import useRequestTargets from '@app/hooks/useRequestTargets';
import useSettings from '@app/hooks/useSettings';
import useToasts from '@app/hooks/useToasts';
import { Permission, useUser } from '@app/hooks/useUser';
import globalMessages from '@app/i18n/globalMessages';
import defineMessages from '@app/utils/defineMessages';
import {
  quickRequestMovie,
  quickRequestTvSeasons,
} from '@app/utils/quickRequest';
import {
  groupRequests,
  isMissing,
  matchesSlot,
  requestTarget,
  slotCoveredSeasons,
  targetServer,
} from '@app/utils/serviceRequestStatus';
import { ArrowDownTrayIcon } from '@heroicons/react/24/outline';
import {
  CheckIcon,
  InformationCircleIcon,
  XMarkIcon,
} from '@heroicons/react/24/solid';
import { MediaRequestStatus, MediaStatus } from '@shared/constants/media';
import type Media from '@shared/entity/Media';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import type { RequestTarget } from '@shared/interfaces/api/requestInterfaces';
import axios from 'axios';
import { useState } from 'react';
import { useIntl } from 'react-intl';
import { mutate } from 'swr';

const messages = defineMessages('components.RequestButton', {
  viewrequest: 'View Request',
  viewrequest4k: 'View 4K Request',
  requestmore: 'Request More',
  requestmore4k: 'Request More in 4K',
  requestseason1: 'Request Season 1',
  requestseason14k: 'Request Season 1 in 4K',
  requestall: 'Request All',
  requestall4k: 'Request All in 4K',
  selectseasons: 'Select Seasons…',
  selectseasons4k: 'Select Seasons in 4K…',
  requestepisodes: 'Request Episodes…',
  requestepisodes4k: 'Request Episodes in 4K…',
  watchAhead: 'Watch Ahead…',
  watchAhead4k: 'Watch Ahead in 4K…',
  requestOptions: 'Request options',
  season1Success: 'Season 1 requested successfully!',
  season1Error: 'Could not request season 1. Opening the full request form.',
  requestAllSuccess: 'All seasons requested successfully!',
  requestAllError:
    'Could not request all seasons. Opening the full request form.',
  movieSuccess: 'Requested successfully!',
  movieError: 'Could not request. Opening the full request form.',
  approverequest: 'Approve Request',
  approverequest4k: 'Approve 4K Request',
  declinerequest: 'Decline Request',
  declinerequest4k: 'Decline 4K Request',
  approverequests:
    'Approve {requestCount, plural, one {Request} other {{requestCount} Requests}}',
  declinerequests:
    'Decline {requestCount, plural, one {Request} other {{requestCount} Requests}}',
  approve4krequests:
    'Approve {requestCount, plural, one {4K Request} other {{requestCount} 4K Requests}}',
  decline4krequests:
    'Decline {requestCount, plural, one {4K Request} other {{requestCount} 4K Requests}}',
});
interface ButtonOption {
  id: string;
  text: string;
  /** The versions of the title the option is about, in a menu. */
  versions?: string;
  action: () => void;
  svg?: React.ReactNode;
}

interface RequestButtonProps {
  mediaType: 'movie' | 'tv';
  onUpdate: () => void;
  tmdbId: number;
  media?: Media;
  isShowComplete?: boolean;
  is4kShowComplete?: boolean;
  /** Series: the seasons that exist to be requested. */
  requestableSeasons?: number[];
  episodeRequestsEnabled?: boolean;
}

const RequestButton = ({
  tmdbId,
  onUpdate,
  media,
  mediaType,
  isShowComplete = false,
  is4kShowComplete = false,
  requestableSeasons = [],
  episodeRequestsEnabled = false,
}: RequestButtonProps) => {
  const intl = useIntl();
  const settings = useSettings();
  const { addToast } = useToasts();
  const { user, hasPermission } = useUser();
  const [showRequestModal, setShowRequestModal] = useState(false);
  const [showRequest4kModal, setShowRequest4kModal] = useState(false);
  const [editRequest, setEditRequest] = useState(false);
  const [initialSeasonSelection, setInitialSeasonSelection] = useState<
    'none' | 'all'
  >('none');
  const [initialRequestScope, setInitialRequestScope] = useState<
    'seasons' | 'episodes' | 'watchAhead'
  >('seasons');
  const [isQuickRequesting, setIsQuickRequesting] = useState(false);
  const targets = useRequestTargets(mediaType);

  const instantRequestsEnabled = (is4k: boolean) =>
    mediaType === 'movie'
      ? is4k
        ? settings.currentSettings.movie4kInstantRequestEnabled
        : settings.currentSettings.movieInstantRequestEnabled
      : is4k
        ? settings.currentSettings.series4kInstantRequestEnabled
        : settings.currentSettings.seriesInstantRequestEnabled;

  const pendingRequests = (media?.requests ?? []).filter(
    (request) => request.status === MediaRequestStatus.PENDING
  );
  // All pending requests. Those made together for several versions of the
  // title count as one and are approved or declined as one.
  const activeEntries = groupRequests(
    pendingRequests.filter((request) => !request.is4k)
  );
  const activeRequests = activeEntries.map(([request]) => request);
  const active4kRequests = pendingRequests.filter((request) => request.is4k);

  // Current user's pending request, or the first pending request
  const currentRequest = (requests: MediaRequest[]) =>
    requests.find((request) => request.requestedBy.id === user?.id) ??
    requests.at(0);
  const activeRequest = currentRequest(activeRequests);
  const active4kRequest = currentRequest(active4kRequests);

  const isVersioned = activeEntries
    .flat()
    .some((request) => request.isServiceRequest);
  const versionName = useVersionName(isVersioned ? mediaType : undefined);
  // The versions some pending requests are for, unless all are standard.
  const versionsOf = (requests: MediaRequest[]) =>
    isVersioned
      ? [
          ...new Set(
            activeEntries
              .filter(([request]) => requests.includes(request))
              .flat()
              .map((request) => versionName(requestTarget(request)))
          ),
        ]
          .filter(Boolean)
          .join(', ')
      : undefined;

  const modifyRequest = async (
    request: MediaRequest,
    type: 'approve' | 'decline'
  ) => {
    const response = await axios.post(`/api/v1/request/${request.id}/${type}`);

    if (response) {
      onUpdate();
      mutate('/api/v1/request/count');
    }
  };

  const modifyRequests = async (
    requests: MediaRequest[],
    type: 'approve' | 'decline'
  ): Promise<void> => {
    if (!requests) {
      return;
    }

    await Promise.all(
      requests.map(async (request) => {
        return axios.post(`/api/v1/request/${request.id}/${type}`);
      })
    );

    onUpdate();
    mutate('/api/v1/request/count');
  };

  const openTvModal = (is4k: boolean, selection: 'none' | 'all' = 'none') => {
    setEditRequest(false);
    setInitialSeasonSelection(selection);
    setInitialRequestScope('seasons');
    if (is4k) {
      setShowRequest4kModal(true);
    } else {
      setShowRequestModal(true);
    }
  };

  const openEpisodeModal = (
    is4k: boolean,
    scope: 'episodes' | 'watchAhead' = 'episodes'
  ) => {
    setEditRequest(false);
    setInitialSeasonSelection('none');
    setInitialRequestScope(scope);
    if (is4k) {
      setShowRequest4kModal(true);
    } else {
      setShowRequestModal(true);
    }
  };

  const requestSeason1 = async (is4k: boolean) => {
    if (isQuickRequesting) {
      return;
    }

    setIsQuickRequesting(true);
    try {
      await quickRequestTvSeasons({
        tmdbId,
        seasons: [1],
        is4k,
      });
      addToast(intl.formatMessage(messages.season1Success), {
        appearance: 'success',
        autoDismiss: true,
      });
      onUpdate();
    } catch {
      addToast(intl.formatMessage(messages.season1Error), {
        appearance: 'warning',
        autoDismiss: true,
      });
      openTvModal(is4k, 'none');
    } finally {
      setIsQuickRequesting(false);
    }
  };

  const requestAllSeasons = async (is4k: boolean) => {
    if (isQuickRequesting) {
      return;
    }

    setIsQuickRequesting(true);
    try {
      await quickRequestTvSeasons({
        tmdbId,
        seasons: 'all',
        is4k,
      });
      addToast(intl.formatMessage(messages.requestAllSuccess), {
        appearance: 'success',
        autoDismiss: true,
      });
      onUpdate();
    } catch {
      addToast(intl.formatMessage(messages.requestAllError), {
        appearance: 'warning',
        autoDismiss: true,
      });
      openTvModal(is4k, 'all');
    } finally {
      setIsQuickRequesting(false);
    }
  };

  const requestMovie = async (is4k: boolean) => {
    if (isQuickRequesting) {
      return;
    }

    setIsQuickRequesting(true);
    try {
      await quickRequestMovie({ tmdbId, is4k });
      addToast(intl.formatMessage(messages.movieSuccess), {
        appearance: 'success',
        autoDismiss: true,
      });
      onUpdate();
    } catch {
      addToast(intl.formatMessage(messages.movieError), {
        appearance: 'warning',
        autoDismiss: true,
      });
      setEditRequest(false);
      if (is4k) {
        setShowRequest4kModal(true);
      } else {
        setShowRequestModal(true);
      }
    } finally {
      setIsQuickRequesting(false);
    }
  };

  const buttons: ButtonOption[] = [];

  // If there are pending requests, show request management options first
  if (activeRequest || active4kRequest) {
    if (
      activeRequest &&
      (activeRequest.requestedBy.id === user?.id ||
        (activeRequests.length === 1 &&
          hasPermission(Permission.MANAGE_REQUESTS)))
    ) {
      buttons.push({
        id: 'active-request',
        text: intl.formatMessage(messages.viewrequest),
        versions: versionsOf([activeRequest]),
        action: () => {
          setEditRequest(true);
          setInitialSeasonSelection('none');
          setShowRequestModal(true);
        },
        svg: <InformationCircleIcon />,
      });
    }

    if (
      activeRequest &&
      hasPermission(Permission.MANAGE_REQUESTS) &&
      mediaType === 'movie' &&
      // Several people can have asked for different versions of a movie.
      !(isVersioned && activeRequests.length > 1)
    ) {
      buttons.push(
        {
          id: 'approve-request',
          text: intl.formatMessage(messages.approverequest),
          versions: versionsOf([activeRequest]),
          action: () => {
            modifyRequest(activeRequest, 'approve');
          },
          svg: <CheckIcon />,
        },
        {
          id: 'decline-request',
          text: intl.formatMessage(messages.declinerequest),
          versions: versionsOf([activeRequest]),
          action: () => {
            modifyRequest(activeRequest, 'decline');
          },
          svg: <XMarkIcon />,
        }
      );
    } else if (
      activeRequests.length > 0 &&
      hasPermission(Permission.MANAGE_REQUESTS)
    ) {
      buttons.push(
        {
          id: 'approve-request-batch',
          text: intl.formatMessage(messages.approverequests, {
            requestCount: activeRequests.length,
          }),
          versions: versionsOf(activeRequests),
          action: () => {
            modifyRequests(activeRequests, 'approve');
          },
          svg: <CheckIcon />,
        },
        {
          id: 'decline-request-batch',
          text: intl.formatMessage(messages.declinerequests, {
            requestCount: activeRequests.length,
          }),
          versions: versionsOf(activeRequests),
          action: () => {
            modifyRequests(activeRequests, 'decline');
          },
          svg: <XMarkIcon />,
        }
      );
    }

    if (
      active4kRequest &&
      (active4kRequest.requestedBy.id === user?.id ||
        (active4kRequests.length === 1 &&
          hasPermission(Permission.MANAGE_REQUESTS)))
    ) {
      buttons.push({
        id: 'active-4k-request',
        text: intl.formatMessage(messages.viewrequest4k),
        action: () => {
          setEditRequest(true);
          setInitialSeasonSelection('none');
          setShowRequest4kModal(true);
        },
        svg: <InformationCircleIcon />,
      });
    }

    if (
      active4kRequest &&
      hasPermission(Permission.MANAGE_REQUESTS) &&
      mediaType === 'movie'
    ) {
      buttons.push(
        {
          id: 'approve-4k-request',
          text: intl.formatMessage(messages.approverequest4k),
          action: () => {
            modifyRequest(active4kRequest, 'approve');
          },
          svg: <CheckIcon />,
        },
        {
          id: 'decline-4k-request',
          text: intl.formatMessage(messages.declinerequest4k),
          action: () => {
            modifyRequest(active4kRequest, 'decline');
          },
          svg: <XMarkIcon />,
        }
      );
    } else if (
      active4kRequests.length > 0 &&
      hasPermission(Permission.MANAGE_REQUESTS) &&
      mediaType === 'tv'
    ) {
      buttons.push(
        {
          id: 'approve-4k-request-batch',
          text: intl.formatMessage(messages.approve4krequests, {
            requestCount: active4kRequests.length,
          }),
          action: () => {
            modifyRequests(active4kRequests, 'approve');
          },
          svg: <CheckIcon />,
        },
        {
          id: 'decline-4k-request-batch',
          text: intl.formatMessage(messages.decline4krequests, {
            requestCount: active4kRequests.length,
          }),
          action: () => {
            modifyRequests(active4kRequests, 'decline');
          },
          svg: <XMarkIcon />,
        }
      );
    }
  }

  // A series version takes more seasons once its own pending request, which
  // can be edited instead, is out of the way.
  const lacksSeasons = (target: RequestTarget) =>
    !!media &&
    !pendingRequests.some(
      (request) =>
        request.requestedBy.id === user?.id &&
        matchesSlot(request, false, targetServer(target))
    ) &&
    !(target === 'standard'
      ? isShowComplete
      : requestableSeasons.every((season) =>
          slotCoveredSeasons(media, false, target).includes(season)
        ));
  const isBlocklisted = media?.status === MediaStatus.BLOCKLISTED;
  // Labelled servers take whole seasons only.
  const canRequestEpisodes =
    episodeRequestsEnabled &&
    targets.includes('standard') &&
    (isMissing(media, 'standard') || lacksSeasons('standard'));

  // One request button for every version the user's requests are for. The
  // backend skips the versions that need nothing.
  if (
    !isBlocklisted &&
    targets.some((target) => isMissing(media, target)) &&
    hasPermission(
      [
        Permission.REQUEST,
        mediaType === 'movie'
          ? Permission.REQUEST_MOVIE
          : Permission.REQUEST_TV,
      ],
      { type: 'or' }
    )
  ) {
    if (mediaType === 'tv') {
      if (instantRequestsEnabled(false)) {
        buttons.push(
          {
            id: 'request-season-1',
            text: intl.formatMessage(messages.requestseason1),
            action: () => {
              requestSeason1(false);
            },
            svg: <ArrowDownTrayIcon />,
          },
          {
            id: 'request-all',
            text: intl.formatMessage(messages.requestall),
            action: () => {
              void requestAllSeasons(false);
            },
            svg: <ArrowDownTrayIcon />,
          }
        );
      }
      buttons.push({
        id: 'select-seasons',
        text: intl.formatMessage(messages.selectseasons),
        action: () => {
          openTvModal(false, 'none');
        },
        svg: <ArrowDownTrayIcon />,
      });
      if (canRequestEpisodes) {
        buttons.push({
          id: 'request-episodes',
          text: intl.formatMessage(messages.requestepisodes),
          action: () => openEpisodeModal(false),
          svg: <ArrowDownTrayIcon />,
        });
      }
    } else {
      buttons.push({
        id: 'request',
        text: intl.formatMessage(globalMessages.request),
        action: () => {
          if (instantRequestsEnabled(false)) {
            void requestMovie(false);
          } else {
            setEditRequest(false);
            setShowRequestModal(true);
          }
        },
        svg: <ArrowDownTrayIcon />,
      });
    }
  } else if (
    mediaType === 'tv' &&
    !isBlocklisted &&
    targets.some(lacksSeasons) &&
    hasPermission([Permission.REQUEST, Permission.REQUEST_TV], {
      type: 'or',
    })
  ) {
    buttons.push({
      id: 'request-more',
      text: intl.formatMessage(messages.requestmore),
      action: () => {
        openTvModal(false, 'none');
      },
      svg: <ArrowDownTrayIcon />,
    });
    if (canRequestEpisodes) {
      buttons.push({
        id: 'request-episodes-more',
        text: intl.formatMessage(messages.requestepisodes),
        action: () => openEpisodeModal(false),
        svg: <ArrowDownTrayIcon />,
      });
    }
  }

  // 4K request button
  if (
    (!media ||
      media.status4k === MediaStatus.UNKNOWN ||
      (media.status4k === MediaStatus.DELETED && !active4kRequest)) &&
    hasPermission(
      [
        Permission.REQUEST_4K,
        mediaType === 'movie'
          ? Permission.REQUEST_4K_MOVIE
          : Permission.REQUEST_4K_TV,
      ],
      { type: 'or' }
    ) &&
    ((settings.currentSettings.movie4kEnabled && mediaType === 'movie') ||
      (settings.currentSettings.series4kEnabled && mediaType === 'tv'))
  ) {
    if (mediaType === 'tv') {
      if (instantRequestsEnabled(true)) {
        buttons.push(
          {
            id: 'request-season-1-4k',
            text: intl.formatMessage(messages.requestseason14k),
            action: () => {
              requestSeason1(true);
            },
            svg: <ArrowDownTrayIcon />,
          },
          {
            id: 'request-all-4k',
            text: intl.formatMessage(messages.requestall4k),
            action: () => {
              void requestAllSeasons(true);
            },
            svg: <ArrowDownTrayIcon />,
          }
        );
      }
      buttons.push({
        id: 'select-seasons-4k',
        text: intl.formatMessage(messages.selectseasons4k),
        action: () => {
          openTvModal(true, 'none');
        },
        svg: <ArrowDownTrayIcon />,
      });
      if (episodeRequestsEnabled) {
        buttons.push({
          id: 'request-episodes-4k',
          text: intl.formatMessage(messages.requestepisodes4k),
          action: () => openEpisodeModal(true),
          svg: <ArrowDownTrayIcon />,
        });
      }
    } else {
      buttons.push({
        id: 'request4k',
        text: intl.formatMessage(globalMessages.request4k),
        action: () => {
          if (instantRequestsEnabled(true)) {
            void requestMovie(true);
          } else {
            setEditRequest(false);
            setShowRequest4kModal(true);
          }
        },
        svg: <ArrowDownTrayIcon />,
      });
    }
  } else if (
    mediaType === 'tv' &&
    (!active4kRequest || active4kRequest.requestedBy.id !== user?.id) &&
    hasPermission([Permission.REQUEST_4K, Permission.REQUEST_4K_TV], {
      type: 'or',
    }) &&
    media &&
    media.status4k !== MediaStatus.BLOCKLISTED &&
    !is4kShowComplete &&
    settings.currentSettings.series4kEnabled
  ) {
    buttons.push({
      id: 'request-more-4k',
      text: intl.formatMessage(messages.requestmore4k),
      action: () => {
        openTvModal(true, 'none');
      },
      svg: <ArrowDownTrayIcon />,
    });
    if (episodeRequestsEnabled) {
      buttons.push({
        id: 'request-episodes-more-4k',
        text: intl.formatMessage(messages.requestepisodes4k),
        action: () => openEpisodeModal(true),
        svg: <ArrowDownTrayIcon />,
      });
    }
  }

  // Offer Watch Ahead wherever an episode request is permitted.
  for (const is4k of [false, true]) {
    const episodeOption = buttons.findIndex((button) =>
      is4k
        ? button.id === 'request-episodes-4k' ||
          button.id === 'request-episodes-more-4k'
        : button.id === 'request-episodes' ||
          button.id === 'request-episodes-more'
    );
    if (episodeOption !== -1) {
      buttons.splice(episodeOption + 1, 0, {
        id: is4k ? 'watch-ahead-4k' : 'watch-ahead',
        text: intl.formatMessage(
          is4k ? messages.watchAhead4k : messages.watchAhead
        ),
        action: () => openEpisodeModal(is4k, 'watchAhead'),
        svg: <ArrowDownTrayIcon />,
      });
    }
  }

  const [buttonOne, ...others] = buttons;

  if (!buttonOne) {
    return null;
  }

  return (
    <>
      <RequestModal
        tmdbId={tmdbId}
        show={showRequestModal}
        type={mediaType}
        initialSeasonSelection={
          mediaType === 'tv' ? initialSeasonSelection : 'none'
        }
        initialRequestScope={initialRequestScope}
        editRequest={editRequest ? activeRequest : undefined}
        onComplete={() => {
          onUpdate();
          setShowRequestModal(false);
          setInitialSeasonSelection('none');
        }}
        onCancel={() => {
          setShowRequestModal(false);
          setInitialSeasonSelection('none');
        }}
      />
      <RequestModal
        tmdbId={tmdbId}
        show={showRequest4kModal}
        type={mediaType}
        initialSeasonSelection={
          mediaType === 'tv' ? initialSeasonSelection : 'none'
        }
        initialRequestScope={initialRequestScope}
        editRequest={editRequest ? active4kRequest : undefined}
        is4k
        onComplete={() => {
          onUpdate();
          setShowRequest4kModal(false);
          setInitialSeasonSelection('none');
        }}
        onCancel={() => {
          setShowRequest4kModal(false);
          setInitialSeasonSelection('none');
        }}
      />
      <ButtonWithDropdown
        dropdownLabel={intl.formatMessage(messages.requestOptions)}
        text={
          <>
            {buttonOne.svg}
            <span>
              {isQuickRequesting &&
              (buttonOne.id.startsWith('request-season-1') ||
                buttonOne.id.startsWith('request-all') ||
                buttonOne.id === 'request' ||
                buttonOne.id === 'request4k')
                ? intl.formatMessage(globalMessages.requesting)
                : buttonOne.text}
            </span>
          </>
        }
        onClick={buttonOne.action}
        disabled={isQuickRequesting}
        className="ml-2"
      >
        {others.length > 0
          ? others.map((button) => (
              <ButtonWithDropdown.Item
                className="min-h-[44px]"
                onClick={() => {
                  window.setTimeout(() => button.action(), 0);
                }}
                key={`request-option-${button.id}`}
              >
                {button.svg}
                <span>
                  {button.text}
                  {button.versions && (
                    <span className="block whitespace-normal text-xs font-normal opacity-75">
                      {button.versions}
                    </span>
                  )}
                </span>
              </ButtonWithDropdown.Item>
            ))
          : null}
      </ButtonWithDropdown>
    </>
  );
};

export default RequestButton;
