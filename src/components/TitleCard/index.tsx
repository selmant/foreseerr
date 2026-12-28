import Spinner from '@app/assets/spinner.svg';
import BlocklistModal from '@app/components/BlocklistModal';
import Button from '@app/components/Common/Button';
import CachedImage from '@app/components/Common/CachedImage';
import RatingBadges from '@app/components/Common/RatingBadges';
import StatusBadgeMini from '@app/components/Common/StatusBadgeMini';
import Tooltip from '@app/components/Common/Tooltip';
import { Transition } from '@app/components/Common/Transition';
import RequestModal from '@app/components/RequestModal';
import ErrorCard from '@app/components/TitleCard/ErrorCard';
import MediaActionControls from '@app/components/TitleCard/MediaActionControls';
import Placeholder from '@app/components/TitleCard/Placeholder';
import TvRequestMenu from '@app/components/TitleCard/TvRequestMenu';
import { usePlayInApp } from '@app/context/foreseerrPlayer';
import { useIsTouch } from '@app/hooks/useIsTouch';
import { useMediaActionCapabilities } from '@app/hooks/useMediaActions';
import useRequestTargets from '@app/hooks/useRequestTargets';
import useSettings from '@app/hooks/useSettings';
import useToasts from '@app/hooks/useToasts';
import { Permission, UserType, useUser } from '@app/hooks/useUser';
import globalMessages from '@app/i18n/globalMessages';
import defineMessages from '@app/utils/defineMessages';
import {
  quickRequestMovie,
  quickRequestTvSeasons,
} from '@app/utils/quickRequest';
import {
  isMissing,
  mainStatus,
  mainTarget,
  slotDownloads,
  slotStatus,
  targetServer,
  type SlotStatus,
} from '@app/utils/serviceRequestStatus';
import { withProperties } from '@app/utils/typeHelpers';
import {
  ArrowDownTrayIcon,
  BookmarkIcon,
  EyeIcon,
  EyeSlashIcon,
  MinusCircleIcon,
  QueueListIcon,
} from '@heroicons/react/24/outline';
import { CogIcon, PlayIcon } from '@heroicons/react/24/solid';
import type { RatingResponse } from '@shared/api/ratings';
import { MediaStatus } from '@shared/constants/media';
import type Media from '@shared/entity/Media';
import type { MediaServiceStatus } from '@shared/entity/Media';
import type { Watchlist } from '@shared/entity/Watchlist';
import type { MediaType } from '@shared/models/Search';
import axios from 'axios';
import { Fragment, useCallback, useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link, useNavigate } from 'react-router';
import { mutate } from 'swr';

interface TitleCardProps {
  id: number;
  image?: string;
  summary?: string;
  year?: string;
  title: string;
  userScore?: number;
  ratings?: RatingResponse | null;
  mediaType: MediaType;
  status?: MediaStatus;
  /** The versions of the title on labelled servers. */
  serviceStatuses?: MediaServiceStatus[];
  requests?: Media['requests'];
  awaitingRequests?: boolean;
  canExpand?: boolean;
  inProgress?: boolean;
  isAddedToWatchlist?: number | boolean;
  mutateParent?: () => void;
  /** Owned-media / Library shelves: hide request chrome, optional play. */
  libraryMode?: boolean;
  subtitle?: string;
  progressPercent?: number;
  jellyfinItemId?: string | null;
  playItemId?: string | null;
  jellyfinSeriesId?: string | null;
  mediaUrl?: string | null;
  onLibraryOpenSeries?: (jellyfinSeriesId: string) => void;
  onLibraryManage?: () => void;
  /** Hover, focus, or tap opened (true) or closed (false) the detail overlay. */
  onShowDetailChange?: (shown: boolean) => void;
  /**
   * An extra badge under the ratings, given whether the detail overlay is
   * open (hover, focus or tap). Clicks on its buttons don't open the title.
   */
  extraBadge?: (shown: boolean) => React.ReactNode;
}

const messages = defineMessages('components.TitleCard', {
  addToWatchList: 'Add To Watchlist',
  removeFromWatchList: 'Remove From Watchlist',
  watchlistSuccess:
    '<strong>{title}</strong> added to watchlist  successfully!',
  watchlistDeleted:
    '<strong>{title}</strong> Removed from watchlist  successfully!',
  watchlistCancel: 'watchlist for <strong>{title}</strong> canceled.',
  watchlistError: 'Something went wrong. Please try again.',
  requestseason1: 'Season 1',
  requestall: 'Request All',
  selectseasons: 'Select Seasons…',
  requestepisodes: 'Episodes…',
  seasons: 'Seasons',
  season1Success: 'Season 1 requested successfully!',
  season1Error: 'Could not request season 1. Opening the full request form.',
  requestAllSuccess: 'All seasons requested successfully!',
  requestAllError:
    'Could not request all seasons. Opening the full request form.',
  movieSuccess: 'Requested successfully!',
  movieError: 'Could not request. Opening the full request form.',
  play: 'Play',
  manage: 'Manage in {service}',
});

/** Whether a title with this status can be requested. */
const isRequestable = (status?: SlotStatus) =>
  !status || status === MediaStatus.UNKNOWN || status === MediaStatus.DELETED;

const TitleCard = ({
  id,
  image,
  summary,
  year,
  title,
  userScore,
  ratings,
  status,
  serviceStatuses,
  requests,
  awaitingRequests,
  mediaType,
  isAddedToWatchlist = false,
  inProgress = false,
  canExpand = false,
  mutateParent,
  libraryMode = false,
  subtitle,
  progressPercent,
  jellyfinItemId,
  playItemId,
  jellyfinSeriesId,
  mediaUrl,
  onLibraryOpenSeries,
  onLibraryManage,
  onShowDetailChange,
  extraBadge,
}: TitleCardProps) => {
  const isTouch = useIsTouch();
  const intl = useIntl();
  const navigate = useNavigate();
  const displayYear = year?.slice(0, 4);
  const cardLabel = [title, displayYear, subtitle].filter(Boolean).join(', ');
  const settings = useSettings();
  const { user, hasPermission } = useUser();
  const play = usePlayInApp();
  const [isUpdating, setIsUpdating] = useState(false);
  const { data: mediaActionCapabilities } = useMediaActionCapabilities();
  const surfaceCapabilities =
    mediaType === 'movie'
      ? mediaActionCapabilities?.movie
      : mediaActionCapabilities?.tv;
  const mediaActionsEnabled = Boolean(
    (surfaceCapabilities?.watched || surfaceCapabilities?.rating) &&
    (mediaType === 'movie' || mediaType === 'tv')
  );
  const targets = useRequestTargets(mediaType === 'tv' ? 'tv' : 'movie');
  const media = { status, serviceStatuses, requests };
  const targetState = JSON.stringify([
    mediaType,
    id,
    targets.map((target) => [target, slotStatus(media, target)]),
    requests?.map(({ id, status }) => [id, status]),
  ]);
  const titleStatus = awaitingRequests ? undefined : mainStatus(media, targets);
  const mainServer = targetServer(mainTarget(targets));
  const [currentStatus, setCurrentStatus] = useState(titleStatus);
  const [isRequested, setIsRequested] = useState(false);
  // The status is that of one version; the user's requests can be for others.
  const canRequest =
    !awaitingRequests &&
    !isRequested &&
    (isRequestable(currentStatus) ||
      (currentStatus !== MediaStatus.BLOCKLISTED &&
        targets.some((target) => isMissing(media, target))));
  const [showDetail, setShowDetail] = useState(false);
  const [showRequestModal, setShowRequestModal] = useState(false);
  const [initialSeasonSelection, setInitialSeasonSelection] = useState<
    'none' | 'all'
  >('none');
  const [initialRequestScope, setInitialRequestScope] = useState<
    'seasons' | 'episodes'
  >('seasons');
  const [showTvMenu, setShowTvMenu] = useState(false);
  const [isQuickRequesting, setIsQuickRequesting] = useState(false);
  const { addToast } = useToasts();
  const [toggleWatchlist, setToggleWatchlist] =
    useState<boolean>(!isAddedToWatchlist);
  const [showBlocklistModal, setShowBlocklistModal] = useState(false);
  const cardRef = useRef<HTMLDivElement>(null);
  const surfaceRef = useRef<HTMLDivElement>(null);
  const pointerOverSurface = useRef<Event | null>(null);
  // Whether the card was open when the current press began. Focus (fired
  // between pointerdown and click) opens the card, so reading showDetail in
  // the click handler would make a first touch tap navigate.
  const openAtPress = useRef(false);
  useEffect(() => {
    setCurrentStatus(titleStatus);
    setIsRequested(false);
  }, [titleStatus, targetState]);

  useEffect(() => {
    onShowDetailChange?.(showDetail);
  }, [showDetail, onShowDetailChange]);

  /**
   * An open card stays open while its menu or a modal is up, or it has keyboard
   * focus. Focus left by a click (a button, or the rating button the popover
   * hands focus back to after saving) does not hold it open for the mouse.
   */
  const keepDetailOpen = useCallback(
    (surface: HTMLElement) => {
      const focused = document.activeElement;
      return (
        showTvMenu ||
        showRequestModal ||
        showBlocklistModal ||
        Boolean(focused?.closest('[role="dialog"], [role="menu"]')) ||
        (surface.contains(focused) &&
          Boolean(focused?.matches(':focus-visible')))
      );
    },
    [showTvMenu, showRequestModal, showBlocklistModal]
  );

  // React derives mouseleave from mouseout, which Chromium never sends when
  // the element under the pointer is replaced (the request button or a watched
  // icon swapping once data loads) and the pointer then leaves on its next
  // move. The pointerover on whatever it moved to still arrives, so one that
  // did not pass through this card's tree means the pointer has left it.
  useEffect(() => {
    if (!showDetail) return;
    const onPointerOver = (event: PointerEvent) => {
      const surface = surfaceRef.current;
      if (
        event.pointerType === 'touch' ||
        event === pointerOverSurface.current ||
        !surface ||
        keepDetailOpen(surface)
      ) {
        return;
      }
      setShowDetail(false);
    };
    document.addEventListener('pointerover', onPointerOver);
    return () => document.removeEventListener('pointerover', onPointerOver);
  }, [showDetail, keepDetailOpen]);

  const markRequested = useCallback(
    (newStatus: MediaStatus) => {
      setCurrentStatus((current) =>
        isRequestable(current) ? newStatus : current
      );
      setIsRequested(true);
      // SWR discards any older in-flight response when revalidating after a write.
      if (mediaType === 'tv' || mediaType === 'movie')
        void mutate(`/api/v1/${mediaType}/${id}`);
    },
    [mediaType, id]
  );

  const requestComplete = useCallback(
    (newStatus: MediaStatus) => {
      markRequested(newStatus);
      setShowRequestModal(false);
      setInitialSeasonSelection('none');
      setInitialRequestScope('seasons');
    },
    [markRequested]
  );

  const openTvRequestModal = (
    selection: 'none' | 'all' = 'none',
    scope: 'seasons' | 'episodes' = 'seasons'
  ) => {
    setShowTvMenu(false);
    setInitialSeasonSelection(selection);
    setInitialRequestScope(scope);
    setShowRequestModal(true);
  };

  const requestSeason1 = async () => {
    if (isQuickRequesting) {
      return;
    }
    setIsQuickRequesting(true);
    setIsUpdating(true);
    try {
      await quickRequestTvSeasons({ tmdbId: id, seasons: [1] });
      addToast(intl.formatMessage(messages.season1Success), {
        appearance: 'success',
        autoDismiss: true,
      });
      markRequested(MediaStatus.PENDING);
      mutateParent?.();
    } catch {
      addToast(intl.formatMessage(messages.season1Error), {
        appearance: 'warning',
        autoDismiss: true,
      });
      openTvRequestModal('none');
    } finally {
      setIsQuickRequesting(false);
      setIsUpdating(false);
    }
  };

  const requestAllSeasons = async () => {
    if (isQuickRequesting) {
      return;
    }
    setShowTvMenu(false);
    setIsQuickRequesting(true);
    setIsUpdating(true);
    try {
      await quickRequestTvSeasons({ tmdbId: id, seasons: 'all' });
      addToast(intl.formatMessage(messages.requestAllSuccess), {
        appearance: 'success',
        autoDismiss: true,
      });
      markRequested(MediaStatus.PENDING);
      mutateParent?.();
    } catch {
      addToast(intl.formatMessage(messages.requestAllError), {
        appearance: 'warning',
        autoDismiss: true,
      });
      openTvRequestModal('all');
    } finally {
      setIsQuickRequesting(false);
      setIsUpdating(false);
    }
  };

  const requestMovieInstant = async () => {
    if (isQuickRequesting) {
      return;
    }
    setIsQuickRequesting(true);
    setIsUpdating(true);
    try {
      await quickRequestMovie({ tmdbId: id });
      addToast(intl.formatMessage(messages.movieSuccess), {
        appearance: 'success',
        autoDismiss: true,
      });
      markRequested(MediaStatus.PENDING);
      mutateParent?.();
    } catch {
      addToast(intl.formatMessage(messages.movieError), {
        appearance: 'warning',
        autoDismiss: true,
      });
      setShowRequestModal(true);
    } finally {
      setIsQuickRequesting(false);
      setIsUpdating(false);
    }
  };

  const requestUpdating = useCallback(
    (status: boolean) => setIsUpdating(status),
    []
  );

  const closeBlocklistModal = useCallback(
    () => setShowBlocklistModal(false),
    []
  );

  const onClickWatchlistBtn = async (): Promise<void> => {
    setIsUpdating(true);
    try {
      const response = await axios.post<Watchlist>('/api/v1/watchlist', {
        tmdbId: id,
        mediaType,
        title,
      });
      mutate('/api/v1/discover/watchlist');
      if (response.data) {
        addToast(
          <span>
            {intl.formatMessage(messages.watchlistSuccess, {
              title,
              strong: (msg: React.ReactNode) => <strong>{msg}</strong>,
            })}
          </span>,
          { appearance: 'success', autoDismiss: true }
        );
      }
    } catch {
      addToast(intl.formatMessage(messages.watchlistError), {
        appearance: 'error',
        autoDismiss: true,
      });
    } finally {
      setIsUpdating(false);
      setToggleWatchlist((prevState) => !prevState);
    }
  };

  const onClickDeleteWatchlistBtn = async (): Promise<void> => {
    setIsUpdating(true);
    try {
      const response = await axios.delete<Watchlist>(
        `/api/v1/watchlist/${id}?mediaType=${mediaType}`
      );

      if (response.status === 204) {
        addToast(
          <span>
            {intl.formatMessage(messages.watchlistDeleted, {
              title,
              strong: (msg: React.ReactNode) => <strong>{msg}</strong>,
            })}
          </span>,
          { appearance: 'info', autoDismiss: true }
        );
      }
    } catch {
      addToast(intl.formatMessage(messages.watchlistError), {
        appearance: 'error',
        autoDismiss: true,
      });
    } finally {
      setIsUpdating(false);
      mutate('/api/v1/discover/watchlist');
      if (mutateParent) {
        mutateParent();
      }
      setToggleWatchlist((prevState) => !prevState);
    }
  };

  const onClickHideItemBtn = async (): Promise<void> => {
    setIsUpdating(true);
    const topNode = cardRef.current;

    if (topNode) {
      try {
        if (mediaType === 'collection') {
          await axios.post(`/api/v1/blocklist/collection/${id}`);
        } else {
          await axios.post('/api/v1/blocklist', {
            tmdbId: id,
            mediaType,
            title,
            user: user?.id,
          });
        }
        addToast(
          <span>
            {intl.formatMessage(globalMessages.blocklistSuccess, {
              title,
              strong: (msg: React.ReactNode) => <strong>{msg}</strong>,
            })}
          </span>,
          { appearance: 'success', autoDismiss: true }
        );
        setCurrentStatus(MediaStatus.BLOCKLISTED);
        if (mutateParent) {
          mutateParent();
        }
      } catch (e) {
        if (e?.response?.status === 412) {
          addToast(
            <span>
              {intl.formatMessage(globalMessages.blocklistDuplicateError, {
                title,
                strong: (msg: React.ReactNode) => <strong>{msg}</strong>,
              })}
            </span>,
            { appearance: 'info', autoDismiss: true }
          );
        } else {
          addToast(intl.formatMessage(globalMessages.blocklistError), {
            appearance: 'error',
            autoDismiss: true,
          });
        }
      }

      setIsUpdating(false);
      closeBlocklistModal();
    } else {
      addToast(intl.formatMessage(globalMessages.blocklistError), {
        appearance: 'error',
        autoDismiss: true,
      });
    }
  };

  const onClickShowBlocklistBtn = async (): Promise<void> => {
    setIsUpdating(true);
    const topNode = cardRef.current;

    if (topNode) {
      try {
        if (mediaType === 'collection') {
          const res = await axios.delete(`/api/v1/blocklist/collection/${id}`);

          if (res.status === 204) {
            addToast(
              <span>
                {intl.formatMessage(globalMessages.removeFromBlocklistSuccess, {
                  title,
                  strong: (msg: React.ReactNode) => <strong>{msg}</strong>,
                })}
              </span>,
              { appearance: 'success', autoDismiss: true }
            );
            setCurrentStatus(MediaStatus.UNKNOWN);
            if (mutateParent) {
              mutateParent();
            }
          } else {
            addToast(intl.formatMessage(globalMessages.blocklistError), {
              appearance: 'error',
              autoDismiss: true,
            });
          }
        } else {
          const res = await axios.delete(
            `/api/v1/blocklist/${id}?mediaType=${mediaType}`
          );

          if (res.status === 204) {
            addToast(
              <span>
                {intl.formatMessage(globalMessages.removeFromBlocklistSuccess, {
                  title,
                  strong: (msg: React.ReactNode) => <strong>{msg}</strong>,
                })}
              </span>,
              { appearance: 'success', autoDismiss: true }
            );
            setCurrentStatus(MediaStatus.UNKNOWN);
            if (mutateParent) {
              mutateParent();
            }
          } else {
            addToast(intl.formatMessage(globalMessages.blocklistError), {
              appearance: 'error',
              autoDismiss: true,
            });
          }
        }
      } catch {
        addToast(intl.formatMessage(globalMessages.blocklistError), {
          appearance: 'error',
          autoDismiss: true,
        });
      }
    } else {
      addToast(intl.formatMessage(globalMessages.blocklistError), {
        appearance: 'error',
        autoDismiss: true,
      });
    }

    setIsUpdating(false);
  };

  const closeModal = useCallback(() => {
    setShowRequestModal(false);
    setInitialSeasonSelection('none');
    setInitialRequestScope('seasons');
  }, []);

  // Labelled servers take whole seasons only.
  const canRequestEpisodes =
    !awaitingRequests &&
    !isRequested &&
    Boolean(settings.currentSettings.episodeRequestsEnabled) &&
    targets.includes('standard') &&
    isRequestable(currentStatus);

  const showRequestButton =
    !libraryMode &&
    hasPermission(
      [
        Permission.REQUEST,
        mediaType === 'movie' || mediaType === 'collection'
          ? Permission.REQUEST_MOVIE
          : Permission.REQUEST_TV,
      ],
      { type: 'or' }
    );

  const showHideButton =
    !libraryMode &&
    hasPermission([Permission.MANAGE_BLOCKLIST], {
      type: 'or',
    });

  // Series rows need a concrete episode id; the series Jellyfin id is not playable.
  const libraryPlayId =
    mediaType === 'tv'
      ? playItemId || undefined
      : playItemId || jellyfinItemId || undefined;
  const showLibraryPlay = Boolean(libraryMode && libraryPlayId);
  const detailHref =
    mediaType === 'movie'
      ? `/movie/${id}`
      : mediaType === 'collection'
        ? `/collection/${id}`
        : `/tv/${id}`;
  const playFallbackUrl = mediaUrl || detailHref;

  const onLibraryPlay = (event: React.MouseEvent) => {
    event.preventDefault();
    event.stopPropagation();
    if (
      libraryPlayId &&
      play({
        provider: 'jellyfin',
        itemId: libraryPlayId,
        fallbackUrl: playFallbackUrl,
        label: title,
        quality: 'standard',
      })
    ) {
      return;
    }
    if (mediaUrl) {
      window.open(mediaUrl, '_blank', 'noopener,noreferrer');
    }
  };

  const isLibrarySeries = Boolean(
    libraryMode && mediaType === 'tv' && jellyfinSeriesId && onLibraryOpenSeries
  );

  const openDetail = (newTab = false) => {
    if (newTab && !isLibrarySeries) {
      window.open(detailHref, '_blank', 'noopener');
      return;
    }
    if (
      libraryMode &&
      mediaType === 'tv' &&
      jellyfinSeriesId &&
      onLibraryOpenSeries
    ) {
      onLibraryOpenSeries(jellyfinSeriesId);
    } else {
      navigate(detailHref);
    }
  };

  // The badge row and button bar sit above the detail link and span the whole
  // card width, so clicks on their padding, gaps, or the rating badges never
  // reach the link. Treat a click on any non-control part of an open card as a
  // click on the card. Closed cards (first tap on touch) only open.
  const onSurfaceClick = (event: React.MouseEvent<HTMLDivElement>) => {
    const target = event.target as HTMLElement;
    if (
      !openAtPress.current ||
      event.defaultPrevented ||
      isUpdating ||
      showTvMenu ||
      showRequestModal ||
      showBlocklistModal ||
      !event.currentTarget.contains(target) ||
      target.closest('a, button, input, select, textarea, [role="menu"]')
    ) {
      setShowDetail(true);
      return;
    }
    openDetail(event.ctrlKey || event.metaKey || event.shiftKey);
  };

  const onLibraryCardNavigate = (event: React.MouseEvent) => {
    if (
      libraryMode &&
      mediaType === 'tv' &&
      jellyfinSeriesId &&
      onLibraryOpenSeries
    ) {
      event.preventDefault();
      onLibraryOpenSeries(jellyfinSeriesId);
    }
  };

  const onLibraryManageClick = (event: React.MouseEvent) => {
    event.preventDefault();
    event.stopPropagation();
    onLibraryManage?.();
  };

  return (
    <div
      className={canExpand ? 'w-full' : 'w-36 sm:w-36 md:w-44'}
      data-testid="title-card"
      ref={cardRef}
    >
      <RequestModal
        tmdbId={id}
        show={showRequestModal}
        type={
          mediaType === 'movie'
            ? 'movie'
            : mediaType === 'collection'
              ? 'collection'
              : 'tv'
        }
        initialSeasonSelection={
          mediaType === 'tv' ? initialSeasonSelection : 'none'
        }
        initialRequestScope={initialRequestScope}
        onComplete={requestComplete}
        onUpdating={requestUpdating}
        onCancel={closeModal}
      />
      <BlocklistModal
        tmdbId={id}
        type={
          mediaType === 'movie'
            ? 'movie'
            : mediaType === 'collection'
              ? 'collection'
              : 'tv'
        }
        show={showBlocklistModal}
        onCancel={closeBlocklistModal}
        onComplete={onClickHideItemBtn}
        isUpdating={isUpdating}
      />
      <div
        className={`relative transform-gpu cursor-pointer overflow-hidden rounded-xl bg-gray-800 bg-cover outline-none ring-1 transition duration-300 focus-visible:ring-2 focus-visible:ring-indigo-400 motion-reduce:transform-none motion-reduce:transition-none ${
          showDetail
            ? 'scale-105 shadow-lg ring-gray-500'
            : 'scale-100 shadow ring-gray-700'
        }`}
        style={{
          paddingBottom: '150%',
        }}
        ref={surfaceRef}
        onMouseEnter={() => {
          if (!isTouch) {
            setShowDetail(true);
          }
        }}
        onMouseLeave={(e) => {
          if (!keepDetailOpen(e.currentTarget)) {
            setShowDetail(false);
          }
        }}
        onPointerDownCapture={() => {
          openAtPress.current = showDetail;
        }}
        onPointerOver={(event) => {
          // Portaled children (tooltips) count as the card, as for mouseleave.
          pointerOverSurface.current = event.nativeEvent;
        }}
        onFocus={() => setShowDetail(true)}
        onBlur={(event) => {
          if (!event.relatedTarget && !document.hasFocus()) return;
          if (
            !event.currentTarget.contains(event.relatedTarget) &&
            !event.relatedTarget?.closest('[role="dialog"], [role="menu"]') &&
            !showTvMenu &&
            !showRequestModal &&
            !showBlocklistModal
          ) {
            setShowDetail(false);
          }
        }}
        onClick={onSurfaceClick}
        onKeyDown={(event) => {
          if (event.target !== event.currentTarget) return;
          if (event.key === 'Enter') {
            event.preventDefault();
            openDetail();
          }
          if (event.key === 'Escape') setShowDetail(false);
        }}
        role="link"
        aria-label={cardLabel}
        tabIndex={0}
      >
        <div className="absolute inset-0 h-full w-full overflow-hidden">
          <CachedImage
            type="tmdb"
            className="absolute inset-0 h-full w-full"
            alt=""
            src={
              image
                ? `https://image.tmdb.org/t/p/w300_and_h450_face${image}`
                : `/images/seerr_poster_not_found_logo_top.png`
            }
            style={{ width: '100%', height: '100%', objectFit: 'cover' }}
            fill
            loading="lazy"
          />
          {image && !showDetail && !showRequestModal && !showTvMenu && (
            <div
              aria-hidden="true"
              className="pointer-events-none absolute inset-x-0 bottom-0 z-10 bg-gradient-to-t from-gray-950 via-gray-950/80 to-transparent px-2 pb-3 pt-10"
            >
              <p className="line-clamp-2 break-words text-sm font-semibold leading-5 text-white">
                {title}
              </p>
              {(subtitle || displayYear) && (
                <p className="mt-0.5 truncate text-xs text-gray-300">
                  {subtitle || displayYear}
                </p>
              )}
            </div>
          )}
          {progressPercent != null && progressPercent > 0 ? (
            <div className="pointer-events-none absolute bottom-0 left-0 right-0 z-20 h-1 bg-black/70">
              <div
                className="h-full bg-indigo-500"
                style={{ width: `${Math.min(100, progressPercent)}%` }}
              />
            </div>
          ) : null}
          <div className="absolute left-0 right-0 z-30 flex items-start justify-between gap-2 p-2">
            <div className="flex min-w-0 flex-col items-start gap-1.5">
              <div
                className={`pointer-events-none self-start rounded-full border shadow-md ${
                  mediaType === 'movie' || mediaType === 'collection'
                    ? 'border-blue-500 bg-blue-600/80'
                    : 'border-purple-600 bg-purple-600/80'
                }`}
              >
                <div className="flex h-4 items-center px-2 py-2 text-center text-xs font-medium uppercase tracking-wider text-white sm:h-5">
                  {mediaType === 'movie'
                    ? intl.formatMessage(globalMessages.movie)
                    : mediaType === 'collection'
                      ? intl.formatMessage(globalMessages.collection)
                      : intl.formatMessage(globalMessages.tvshow)}
                </div>
              </div>
              <RatingBadges
                item={{ tmdbRating: userScore, ratings }}
                badgeSettings={settings.currentSettings.ratingBadges}
                compact
                expanded={showDetail}
              />
              {extraBadge?.(showDetail)}
            </div>
            <div className="flex shrink-0 flex-col items-end gap-1">
              {showDetail && currentStatus !== MediaStatus.BLOCKLISTED && (
                <div className="flex flex-col gap-1">
                  {mediaActionsEnabled && (
                    <MediaActionControls
                      tmdbId={id}
                      mediaType={mediaType as 'movie' | 'tv'}
                      enabled={mediaActionsEnabled}
                      onStatusChange={mutateParent}
                    />
                  )}
                  {user?.userType !== UserType.PLEX &&
                    !libraryMode &&
                    (toggleWatchlist ? (
                      <Tooltip
                        content={intl.formatMessage(messages.addToWatchList)}
                      >
                        <Button
                          buttonType={'ghost'}
                          className="z-40"
                          buttonSize={'sm'}
                          aria-label={intl.formatMessage(
                            messages.addToWatchList
                          )}
                          onClick={onClickWatchlistBtn}
                        >
                          <BookmarkIcon className={'h-3 text-amber-300'} />
                        </Button>
                      </Tooltip>
                    ) : (
                      <Tooltip
                        content={intl.formatMessage(
                          messages.removeFromWatchList
                        )}
                      >
                        <Button
                          className="z-40"
                          buttonSize={'sm'}
                          aria-label={intl.formatMessage(
                            messages.removeFromWatchList
                          )}
                          onClick={onClickDeleteWatchlistBtn}
                        >
                          <MinusCircleIcon className={'h-3'} />
                        </Button>
                      </Tooltip>
                    ))}
                  {showHideButton &&
                    ![currentStatus, status].some(
                      (known) =>
                        known === MediaStatus.PROCESSING ||
                        known === MediaStatus.AVAILABLE ||
                        known === MediaStatus.PARTIALLY_AVAILABLE ||
                        known === MediaStatus.PENDING
                    ) && (
                      <Tooltip
                        content={intl.formatMessage(
                          globalMessages.addToBlocklist
                        )}
                      >
                        <Button
                          buttonType={'ghost'}
                          className="z-40"
                          buttonSize={'sm'}
                          aria-label={intl.formatMessage(
                            globalMessages.addToBlocklist
                          )}
                          onClick={() => setShowBlocklistModal(true)}
                        >
                          <EyeSlashIcon className={'h-3'} />
                        </Button>
                      </Tooltip>
                    )}
                </div>
              )}
              {showDetail &&
                showHideButton &&
                currentStatus == MediaStatus.BLOCKLISTED && (
                  <Tooltip
                    content={intl.formatMessage(
                      globalMessages.removefromBlocklist
                    )}
                  >
                    <Button
                      buttonType={'ghost'}
                      className="z-40"
                      buttonSize={'sm'}
                      onClick={() => onClickShowBlocklistBtn()}
                    >
                      <EyeIcon className={'h-3'} />
                    </Button>
                  </Tooltip>
                )}
              {currentStatus && currentStatus !== MediaStatus.UNKNOWN && (
                <div className="pointer-events-none z-40 flex">
                  <StatusBadgeMini
                    status={currentStatus}
                    inProgress={
                      mainServer === undefined
                        ? inProgress
                        : slotDownloads(media, mainServer).length > 0
                    }
                    shrink
                  />
                </div>
              )}
            </div>
          </div>
          <Transition
            as={Fragment}
            show={isUpdating}
            enter="transition-opacity ease-in-out duration-300"
            enterFrom="opacity-0"
            enterTo="opacity-100"
            leave="transition-opacity ease-in-out duration-300"
            leaveFrom="opacity-100"
            leaveTo="opacity-0"
          >
            <div className="absolute inset-0 z-40 flex items-center justify-center rounded-xl bg-gray-800/75 text-white">
              <Spinner className="h-10 w-10" />
            </div>
          </Transition>

          <Transition
            as={Fragment}
            show={!image || showDetail || showRequestModal || showTvMenu}
            enter="transition-opacity"
            enterFrom="opacity-0"
            enterTo="opacity-100"
            leave="transition-opacity"
            leaveFrom="opacity-100"
            leaveTo="opacity-0"
          >
            <div className="absolute inset-0 overflow-hidden rounded-xl">
              <Link
                to={detailHref}
                onClick={onLibraryCardNavigate}
                className="absolute inset-0 h-full w-full cursor-pointer overflow-hidden text-left"
                style={{
                  background:
                    'linear-gradient(180deg, rgba(45, 55, 72, 0.4) 0%, rgba(45, 55, 72, 0.9) 100%)',
                }}
              >
                <div
                  className={`flex h-full w-full flex-col ${
                    showDetail ? 'pt-28' : 'pt-14'
                  }`}
                >
                  <div
                    className={`flex min-h-0 flex-1 flex-col justify-end overflow-hidden px-2 text-white ${
                      showLibraryPlay || !showRequestButton || !canRequest
                        ? showLibraryPlay
                          ? 'pb-16'
                          : 'pb-2'
                        : 'pb-16'
                    }`}
                  >
                    {displayYear && (
                      <div className="shrink-0 text-sm font-medium">
                        {displayYear}
                      </div>
                    )}

                    <h3
                      className="shrink-0 whitespace-normal text-xl font-bold leading-tight"
                      style={{
                        WebkitLineClamp: 2,
                        display: '-webkit-box',
                        overflow: 'hidden',
                        WebkitBoxOrient: 'vertical',
                        wordBreak: 'break-word',
                      }}
                      data-testid="title-card-title"
                    >
                      {title}
                    </h3>
                    {subtitle ? (
                      <div className="shrink-0 truncate text-xs text-gray-200">
                        {subtitle}
                      </div>
                    ) : null}
                    {summary && (
                      <div className="min-h-0 shrink overflow-hidden">
                        <div
                          className="whitespace-normal text-xs"
                          style={{
                            WebkitLineClamp:
                              !showRequestButton || !canRequest ? 5 : 3,
                            display: '-webkit-box',
                            overflow: 'hidden',
                            WebkitBoxOrient: 'vertical',
                            wordBreak: 'break-word',
                          }}
                        >
                          {summary}
                        </div>
                      </div>
                    )}
                  </div>
                </div>
              </Link>

              <div className="absolute bottom-0 left-0 right-0 z-40 flex justify-between gap-1 px-2 py-2">
                {showLibraryPlay ? (
                  <Button
                    buttonType="primary"
                    buttonSize="sm"
                    className="z-40 min-h-11 flex-1"
                    onClick={onLibraryPlay}
                  >
                    <PlayIcon className="h-4 w-4" />{' '}
                    <span>{intl.formatMessage(messages.play)}</span>
                  </Button>
                ) : null}
                {libraryMode && onLibraryManage ? (
                  <Tooltip
                    content={intl.formatMessage(messages.manage, {
                      service: mediaType === 'movie' ? 'Radarr' : 'Sonarr',
                    })}
                  >
                    <Button
                      buttonType="default"
                      buttonSize="sm"
                      className="z-40 min-h-11 min-w-11 shrink-0"
                      aria-label={intl.formatMessage(messages.manage, {
                        service: mediaType === 'movie' ? 'Radarr' : 'Sonarr',
                      })}
                      onClick={onLibraryManageClick}
                    >
                      <CogIcon className="!mr-0 h-4 w-4" />
                    </Button>
                  </Tooltip>
                ) : null}
                {showRequestButton &&
                  canRequest &&
                  (mediaType === 'tv' &&
                  settings.currentSettings.seriesInstantRequestEnabled ? (
                    <div className="relative z-40 flex w-full">
                      <button
                        type="button"
                        disabled={isQuickRequesting}
                        className="button-md relative z-40 inline-flex min-h-11 flex-1 items-center justify-center rounded-l-md border border-indigo-500 bg-indigo-600/80 px-2 text-xs font-medium leading-5 text-white transition duration-150 ease-in-out hover:bg-indigo-600 focus-visible:z-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-indigo-200 disabled:cursor-not-allowed disabled:opacity-50"
                        onClick={(e) => {
                          e.preventDefault();
                          e.stopPropagation();
                          setShowTvMenu(false);
                          requestSeason1();
                        }}
                        onMouseDown={(e) => {
                          e.stopPropagation();
                        }}
                      >
                        <ArrowDownTrayIcon className="h-4 w-4" />
                        <span className="ml-1">
                          {isQuickRequesting
                            ? intl.formatMessage(globalMessages.requesting)
                            : intl.formatMessage(messages.requestseason1)}
                        </span>
                      </button>
                      <TvRequestMenu
                        title={title}
                        disabled={isQuickRequesting}
                        episodeRequestsEnabled={canRequestEpisodes}
                        onOpenChange={setShowTvMenu}
                        onRequestAll={() => void requestAllSeasons()}
                        onChooseSeasons={() => {
                          window.setTimeout(
                            () => openTvRequestModal('none'),
                            0
                          );
                        }}
                        onChooseEpisodes={() => {
                          window.setTimeout(
                            () => openTvRequestModal('none', 'episodes'),
                            0
                          );
                        }}
                      />
                    </div>
                  ) : mediaType === 'tv' && canRequestEpisodes ? (
                    <div className="relative z-40 flex w-full overflow-hidden rounded-md border border-indigo-500 bg-indigo-600/80">
                      <button
                        type="button"
                        className="flex min-h-11 flex-1 items-center justify-center px-2 text-xs font-medium text-white transition hover:bg-indigo-600 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-indigo-200"
                        onClick={(e) => {
                          e.preventDefault();
                          e.stopPropagation();
                          openTvRequestModal('none', 'seasons');
                        }}
                      >
                        <ArrowDownTrayIcon className="mr-1 h-4 w-4" />
                        {intl.formatMessage(messages.seasons)}
                      </button>
                      <button
                        type="button"
                        data-testid="title-card-request-episodes"
                        className="flex min-h-11 flex-1 items-center justify-center border-l border-indigo-400 px-2 text-xs font-medium text-white transition hover:bg-indigo-600 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-indigo-200"
                        onClick={(e) => {
                          e.preventDefault();
                          e.stopPropagation();
                          openTvRequestModal('none', 'episodes');
                        }}
                      >
                        <QueueListIcon className="mr-1 h-4 w-4" />
                        {intl.formatMessage(messages.requestepisodes)}
                      </button>
                    </div>
                  ) : mediaType === 'tv' ? (
                    <Button
                      buttonType="primary"
                      buttonSize="sm"
                      className="z-40 min-h-11 w-full"
                      onClick={(e) => {
                        e.preventDefault();
                        e.stopPropagation();
                        openTvRequestModal('none');
                      }}
                    >
                      <ArrowDownTrayIcon />{' '}
                      <span>{intl.formatMessage(messages.selectseasons)}</span>
                    </Button>
                  ) : mediaType === 'movie' || mediaType === 'collection' ? (
                    <Button
                      buttonType="primary"
                      buttonSize="sm"
                      disabled={isQuickRequesting}
                      className="z-40 min-h-11 w-full"
                      onClick={(e) => {
                        e.preventDefault();
                        e.stopPropagation();
                        if (mediaType === 'movie') {
                          if (
                            settings.currentSettings.movieInstantRequestEnabled
                          ) {
                            void requestMovieInstant();
                          } else {
                            setShowRequestModal(true);
                          }
                        } else {
                          setShowRequestModal(true);
                        }
                      }}
                    >
                      <ArrowDownTrayIcon />{' '}
                      <span>
                        {isQuickRequesting
                          ? intl.formatMessage(globalMessages.requesting)
                          : intl.formatMessage(globalMessages.request)}
                      </span>
                    </Button>
                  ) : null)}
              </div>
            </div>
          </Transition>
        </div>
      </div>
    </div>
  );
};

export default withProperties(TitleCard, { Placeholder, ErrorCard });
