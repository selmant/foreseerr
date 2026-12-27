import Alert from '@app/components/Common/Alert';
import Badge from '@app/components/Common/Badge';
import Modal from '@app/components/Common/Modal';
import SegmentedControl from '@app/components/Common/SegmentedControl';
import type { RequestOverrides } from '@app/components/RequestModal/AdvancedRequester';
import AdvancedRequester from '@app/components/RequestModal/AdvancedRequester';
import EditedVersions from '@app/components/RequestModal/EditedVersions';
import EpisodeSelector, {
  type EpisodeSelectorRequestState,
} from '@app/components/RequestModal/EpisodeSelector';
import QuotaDisplay from '@app/components/RequestModal/QuotaDisplay';
import SearchByNameModal from '@app/components/RequestModal/SearchByNameModal';
import { RequestedVersionBadges } from '@app/components/StatusBadge/ServiceStatusBadges';
import { useVersionName } from '@app/hooks/useLabelledServices';
import { useRequestRouting } from '@app/hooks/useRequestTargets';
import useSettings from '@app/hooks/useSettings';
import useToasts from '@app/hooks/useToasts';
import { useUser } from '@app/hooks/useUser';
import globalMessages from '@app/i18n/globalMessages';
import defineMessages from '@app/utils/defineMessages';
import { cancelPending } from '@app/utils/deleteRequests';
import {
  coveredSeasons,
  retainedSeasons,
  editedRequests,
  isOpenRequest,
  matchesSlot,
  requestTarget,
  slotCoveredSeasons,
} from '@app/utils/serviceRequestStatus';
import { MediaRequestStatus, MediaStatus } from '@shared/constants/media';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import type SeasonRequest from '@shared/entity/SeasonRequest';
import type { NonFunctionProperties } from '@shared/interfaces/api/common';
import type { EpisodeSelection } from '@shared/interfaces/api/requestInterfaces';
import type { QuotaResponse } from '@shared/interfaces/api/userInterfaces';
import { isAnimeMedia } from '@shared/lib/anime/detect';
import { Permission } from '@shared/lib/permissions';
import { isSeasonCoveredForFullRequest } from '@shared/lib/seasonRequests';
import type { TvDetails } from '@shared/models/Tv';
import axios from 'axios';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useIntl, type MessageDescriptor } from 'react-intl';
import { Link } from 'react-router';
import useSWR, { mutate } from 'swr';

const messages = defineMessages('components.RequestModal', {
  requestadmin: 'This request will be approved automatically.',
  requestSuccess: '<strong>{title}</strong> requested successfully!',
  requestseriestitle: 'Request Series',
  requestseries4ktitle: 'Request Series in 4K',
  edit: 'Edit Request',
  approve: 'Approve Request',
  saveShared: 'Save without approving',
  otherVersion: 'Save changes for {version}?',
  otherVersionHint:
    '{original} needs none of these seasons. Nothing has been saved. Saving will update the seasons and requester for the group, remove requests that no longer need any seasons, and discard unsaved server changes for {original}. Review the remaining versions before approving.',
  sharedSaved:
    'Saved shared changes for {version}. The request is still pending.',
  cancel: 'Cancel Request',
  pendingrequest: 'Pending Request',
  pending4krequest: 'Pending 4K Request',
  requestfrom: "{username}'s request is pending approval.",
  requestseasons:
    'Request {seasonCount} {seasonCount, plural, one {Season} other {Seasons}}',
  requestseasons4k:
    'Request {seasonCount} {seasonCount, plural, one {Season} other {Seasons}} in 4K',
  alreadyrequested: 'Already Requested',
  selectseason: 'Select Season(s)',
  season: 'Season',
  numberofepisodes: '# of Episodes',
  seasonnumber: 'Season {number}',
  errorediting: 'Something went wrong while editing the request.',
  requestedited: 'Request for <strong>{title}</strong> edited successfully!',
  requestApproved: 'Request for <strong>{title}</strong> approved!',
  requestcancelled: 'Request for <strong>{title}</strong> canceled.',
  autoapproval: 'Automatic Approval',
  requesterror: 'Something went wrong while submitting the request.',
  watchProgressUnavailable:
    "Jellyfin watch progress couldn't be read, so Watch Ahead wasn't changed. Try again once Jellyfin answers, or link the Jellyfin account again if this keeps happening.",
  noSeasonsAvailable:
    'All of the selected seasons are already requested or available.',
  noEpisodesAvailable:
    'All of the selected episodes are already requested or available.',
  pendingapproval: 'Your request is pending approval.',
  seasonsTab: 'Seasons',
  episodesTab: 'Episodes',
  watchAheadTab: 'Watch Ahead',
  requestepisodes:
    'Request {episodeCount} {episodeCount, plural, one {Episode} other {Episodes}}',
  requestepisodes4k:
    'Request {episodeCount} {episodeCount, plural, one {Episode} other {Episodes}} in 4K',
  requestongoing: 'Request This & Future Episodes',
  requestongoing4k: 'Request This & Future Episodes in 4K',
  requestwatchahead: 'Keep {count} Episodes Ahead',
  requestwatchahead4k: 'Keep {count} Episodes Ahead in 4K',
  watchAheadHint:
    'As you watch in Jellyfin, Foreseerr requests the next unwatched episodes so you do not have to pick ranges.',
  watchAheadCountLabel: 'Keep this many unwatched episodes requested',
  watchAheadCountInvalid: 'Enter a number between 1 and 50',
  requestScope: 'Request scope',
  seasonsHint:
    'Request complete seasons. Choose Episodes for a smaller selection, or Watch Ahead to request as you watch.',
  episodesHint:
    'Choose one episode, then add a range or include future episodes from that point.',
  bufferPreset: '{count} episodes',
  bufferPresets: 'Quick episode buffers',
  bufferLimit: 'Choose between 1 and 50 episodes. This applies to this series.',
  bufferDefault: 'Set your default buffer in General settings',
  linkJellyfin: 'Link Jellyfin for watch progress',
  watchAheadNotLinked:
    'Jellyfin is not linked, so this starts from the first episodes until watch progress is available.',
});

interface RequestModalProps extends React.HTMLAttributes<HTMLDivElement> {
  tmdbId: number;
  onCancel?: () => void;
  onComplete?: (newStatus: MediaStatus) => void;
  onUpdating?: (isUpdating: boolean) => void;
  is4k?: boolean;
  /** When `all`, pre-check every requestable season once details load. */
  initialSeasonSelection?: 'none' | 'all';
  initialRequestScope?: 'seasons' | 'episodes' | 'watchAhead';
  initialEpisodeSelection?: EpisodeSelection;
  editRequest?: NonFunctionProperties<MediaRequest>;
}

const TvRequestModal = ({
  onCancel,
  onComplete,
  tmdbId,
  onUpdating,
  editRequest,
  is4k = false,
  initialSeasonSelection = 'none',
  initialRequestScope = 'seasons',
  initialEpisodeSelection: requestedInitialEpisodeSelection,
}: RequestModalProps) => {
  const settings = useSettings();
  const [isUpdating, setIsUpdating] = useState(false);
  const requestInFlight = useRef(false);
  const { addToast } = useToasts();
  const { data, error } = useSWR<TvDetails>(`/api/v1/tv/${tmdbId}`);
  const mediaInfo = data?.mediaInfo;
  // Every version of a group is edited; each can hold different seasons.
  const edited = useMemo(
    () =>
      editRequest
        ? editedRequests<NonFunctionProperties<MediaRequest>>(
            mediaInfo,
            editRequest
          )
        : [],
    [editRequest, mediaInfo]
  );
  const editingSeasons = useMemo(
    () => [
      ...new Set(
        edited.flatMap((request) =>
          (request.seasons ?? []).map((season) => season.seasonNumber)
        )
      ),
    ],
    [edited]
  );
  const [requestOverrides, setRequestOverrides] =
    useState<RequestOverrides | null>(null);
  const routing = useRequestRouting('tv', {
    is4k,
    requesterId: requestOverrides?.user?.id,
    serverId: requestOverrides?.server,
  });
  const targets = useMemo(
    () => (editRequest ? edited.map(requestTarget) : routing.targets),
    [editRequest, edited, routing.targets]
  );
  const isVersioned = targets.some((target) => target !== 'standard');
  const versionName = useVersionName(isVersioned ? 'tv' : undefined);
  const [draft, setDraft] = useState<RequestOverrides | null>(null);
  const [alternate, setAlternate] = useState<number>();
  const alternateRequest = edited.find((item) => item.id === alternate);
  // The seasons that cannot be chosen.
  const requestedSeasons = useMemo(
    () =>
      isVersioned
        ? coveredSeasons(mediaInfo, targets, editingSeasons)
        : slotCoveredSeasons(mediaInfo, is4k, undefined, editingSeasons),
    [editingSeasons, is4k, isVersioned, mediaInfo, targets]
  );
  // Unset until a season is toggled: the other versions of an edited group
  // are only known once the title is loaded.
  const [chosenSeasons, setSelectedSeasons] = useState<number[]>();
  const selectedSeasons = editRequest
    ? (chosenSeasons ?? editingSeasons)
    : // Another requester or server can leave less to request.
      (chosenSeasons ?? []).filter(
        (season) => !requestedSeasons.includes(season)
      );
  const [requestScope, setRequestScope] = useState<
    'seasons' | 'episodes' | 'watchAhead'
  >(
    editRequest?.episodeSelectionType === 'watchAhead'
      ? 'watchAhead'
      : editRequest?.episodeSelectionType
        ? 'episodes'
        : initialRequestScope
  );
  const editEpisodeSelection = useMemo<EpisodeSelection | undefined>(() => {
    if (!editRequest?.episodeSelectionType) {
      return undefined;
    }
    if (editRequest.episodeSelectionType === 'watchAhead') {
      return {
        type: 'watchAhead',
        count: editRequest.watchAheadCount ?? 10,
      };
    }
    if (!editRequest.episodeStartTvdbId) {
      return undefined;
    }
    if (editRequest.episodeSelectionType === 'single') {
      return {
        type: 'single',
        episodeTvdbId: editRequest.episodeStartTvdbId,
      };
    }
    if (
      editRequest.episodeSelectionType === 'range' &&
      editRequest.episodeEndTvdbId
    ) {
      return {
        type: 'range',
        startEpisodeTvdbId: editRequest.episodeStartTvdbId,
        endEpisodeTvdbId: editRequest.episodeEndTvdbId,
      };
    }
    return {
      type: 'after',
      startEpisodeTvdbId: editRequest.episodeStartTvdbId,
    };
  }, [editRequest]);
  const [episodeSelection, setEpisodeSelection] = useState<
    EpisodeSelection | undefined
  >(editEpisodeSelection ?? requestedInitialEpisodeSelection);
  const [episodeCount, setEpisodeCount] = useState(
    editRequest?.episodes?.length ?? 0
  );
  const [episodeSeasonCount, setEpisodeSeasonCount] = useState(
    editRequest?.tvQuotaUnits ?? 0
  );
  const episodeRequestStates = useMemo<EpisodeSelectorRequestState[]>(
    () =>
      (data?.mediaInfo?.requests ?? [])
        .filter(
          (request) =>
            matchesSlot(request, is4k) && request.id !== editRequest?.id
        )
        .flatMap((request) => [
          ...(request.episodes ?? []).map((episode) => ({
            requestId: request.id,
            requestStatus: request.status,
            childStatus: episode.status,
            seasonNumber: episode.seasonNumber,
            tvdbId: episode.tvdbId,
          })),
          ...(request.seasons ?? []).map((season) => ({
            requestId: request.id,
            requestStatus: request.status,
            childStatus: season.status,
            seasonNumber: season.seasonNumber,
          })),
        ]),
    [data?.mediaInfo?.requests, editRequest?.id, is4k]
  );
  const [didApplyInitialSelection, setDidApplyInitialSelection] =
    useState(false);
  const intl = useIntl();
  const { user, hasPermission } = useUser();
  const [watchAheadCount, setWatchAheadCount] = useState(
    editRequest?.watchAheadCount ?? 10
  );
  const [searchModal, setSearchModal] = useState<{
    show: boolean;
  }>({
    show: true,
  });
  const [tvdbId, setTvdbId] = useState<number | undefined>(undefined);
  const { data: quota } = useSWR<QuotaResponse>(
    user &&
      !editRequest?.ignoreQuota &&
      (!requestOverrides?.user?.id || hasPermission(Permission.MANAGE_USERS))
      ? `/api/v1/user/${requestOverrides?.user?.id ?? editRequest?.requestedBy?.id ?? user.id}/quota`
      : null
  );

  // Labelled servers take whole seasons only.
  const episodeRequestsEnabled =
    !!data?.episodeRequestsEnabled && targets.includes('standard');

  useEffect(() => {
    if (
      data &&
      !episodeRequestsEnabled &&
      (requestScope === 'episodes' || requestScope === 'watchAhead')
    ) {
      setRequestScope('seasons');
      setEpisodeSelection(undefined);
    }
  }, [data, episodeRequestsEnabled, requestScope]);

  useEffect(() => {
    if (editRequest?.watchAheadCount != null) {
      return;
    }
    const fromSettings = user?.settings?.watchAheadEpisodeCount;
    if (fromSettings != null) {
      setWatchAheadCount(fromSettings);
    }
  }, [editRequest?.watchAheadCount, user?.settings?.watchAheadEpisodeCount]);

  useEffect(() => {
    if (requestScope !== 'watchAhead') {
      return;
    }
    const count = Math.min(50, Math.max(1, Math.round(watchAheadCount) || 10));
    setEpisodeSelection({ type: 'watchAhead', count });
    setEpisodeCount(count);
    setEpisodeSeasonCount(0);
  }, [requestScope, watchAheadCount]);

  const quotaOwner =
    requestOverrides?.user?.id ?? editRequest?.requestedBy?.id ?? user?.id;
  const retained = retainedSeasons(
    mediaInfo?.requests,
    editRequest?.requestGroup,
    quotaOwner
  );
  const cost = (seasons: number[]) =>
    seasons.filter((n) => !retained.has(n)).length;
  const credit =
    editRequest &&
    editRequest.requestedBy?.id === quotaOwner &&
    !editRequest.ignoreQuota
      ? editRequest.requestGroup
        ? cost(editingSeasons)
        : (editRequest.tvQuotaUnits ?? editingSeasons.length)
      : 0;
  const budget = (quota?.tv.remaining ?? 0) + credit;
  const selectionQuotaUnits =
    requestScope === 'episodes'
      ? episodeSeasonCount
      : requestScope === 'watchAhead'
        ? 0
        : cost(selectedSeasons);
  const currentlyRemaining = budget - selectionQuotaUnits;

  const onEpisodeSelectionChange = useCallback(
    (
      selection: EpisodeSelection | undefined,
      count: number,
      seasonCount: number
    ) => {
      setEpisodeSelection(selection);
      setEpisodeCount(count);
      setEpisodeSeasonCount(seasonCount);
    },
    []
  );

  // The API answers 202 when everything selected is already requested or
  // available.
  const nothingToRequestMessage =
    requestScope === 'seasons'
      ? messages.noSeasonsAvailable
      : messages.noEpisodesAvailable;

  // 502: Jellyfin didn't say how far the viewer is, so nothing was saved.
  const failureMessage = (error: unknown, fallback: MessageDescriptor) =>
    requestScope === 'watchAhead' &&
    axios.isAxiosError(error) &&
    error.response?.status === 502
      ? messages.watchProgressUnavailable
      : fallback;

  const updateRequest = async (alsoApproveRequest = false) => {
    if (!editRequest || requestInFlight.current) {
      return;
    }
    requestInFlight.current = true;
    setIsUpdating(true);

    if (onUpdating) {
      onUpdating(true);
      mutate('/api/v1/request/count');
    }

    try {
      if (
        (requestScope !== 'seasons' && episodeSelection) ||
        (requestScope === 'seasons' && selectedSeasons.length > 0)
      ) {
        // A 202 leaves the group unchanged. Ask before switching versions,
        // and never approve a version whose server settings were not reviewed.
        const candidates = [
          editRequest,
          ...edited.filter((item) => item.id !== editRequest.id),
        ];
        const { id } = alternateRequest ?? editRequest;
        const response = await axios.put(`/api/v1/request/${id}`, {
          mediaType: 'tv',
          userId: requestOverrides?.user?.id,
          // These options are those of one server.
          ...(id === editRequest.id && {
            serverId: requestOverrides?.server,
            profileId: requestOverrides?.profile,
            rootFolder: requestOverrides?.folder,
            languageProfileId: requestOverrides?.language,
            // null clears an earlier choice; left out, it stays.
            metadataLanguageId: requestOverrides
              ? (requestOverrides.metadataLanguage ?? null)
              : undefined,
            tags: requestOverrides?.tags,
          }),
          ...(requestScope === 'seasons'
            ? { seasons: selectedSeasons.toSorted((a, b) => a - b) }
            : { episodeSelection }),
        });
        if (response.status === 202) {
          const next =
            candidates[candidates.findIndex((item) => item.id === id) + 1];
          if (next) setDraft(requestOverrides);
          setAlternate(next?.id);
          if (next) return;
          addToast(intl.formatMessage(nothingToRequestMessage), {
            appearance: 'info',
            autoDismiss: true,
          });
          return;
        }

        if (alsoApproveRequest && !alternateRequest) {
          await axios.post(`/api/v1/request/${id}/approve`);
        }
        mutate('/api/v1/request?filter=all&take=10&sort=modified&skip=0');
        mutate('/api/v1/request/count');
        if (alternateRequest) {
          addToast(
            intl.formatMessage(messages.sharedSaved, {
              version:
                versionName(requestTarget(alternateRequest)) ?? String(id),
            }),
            { appearance: 'success', autoDismiss: true }
          );
          setAlternate(undefined);
          onComplete?.(MediaStatus.PENDING);
          return;
        }
      } else {
        await cancelPending(editRequest, `/api/v1/tv/${tmdbId}`);
      }

      addToast(
        <span>
          {(
            requestScope !== 'seasons'
              ? !!episodeSelection
              : selectedSeasons.length > 0
          )
            ? intl.formatMessage(
                alsoApproveRequest
                  ? messages.requestApproved
                  : messages.requestedited,
                {
                  title: data?.name,
                  strong: (msg: React.ReactNode) => <strong>{msg}</strong>,
                }
              )
            : intl.formatMessage(messages.requestcancelled, {
                title: data?.name,
                strong: (msg: React.ReactNode) => <strong>{msg}</strong>,
              })}
        </span>,
        {
          appearance: 'success',
          autoDismiss: true,
        }
      );
      if (onComplete) {
        onComplete(MediaStatus.PENDING);
      }
    } catch (e) {
      addToast(
        <span>
          {intl.formatMessage(failureMessage(e, messages.errorediting))}
        </span>,
        {
          appearance: 'error',
          autoDismiss: true,
        }
      );
    } finally {
      requestInFlight.current = false;
      setIsUpdating(false);
      if (onUpdating) {
        onUpdating(false);
      }
    }
  };

  const sendRequest = async () => {
    if (requestInFlight.current) return;
    if (requestScope !== 'seasons' && !episodeSelection) {
      return;
    }
    if (
      requestScope === 'seasons' &&
      settings.currentSettings.partialRequestsEnabled &&
      selectedSeasons.length === 0
    ) {
      return;
    }

    requestInFlight.current = true;
    setIsUpdating(true);
    if (onUpdating) {
      onUpdating(true);
      mutate('/api/v1/request/count');
    }

    try {
      let overrideParams = {};
      if (requestOverrides) {
        overrideParams = {
          serverId: requestOverrides.server,
          profileId: requestOverrides.profile,
          rootFolder: requestOverrides.folder,
          languageProfileId: requestOverrides.language,
          metadataLanguageId: requestOverrides.metadataLanguage ?? undefined,
          userId: requestOverrides?.user?.id,
          tags: requestOverrides.tags,
        };
      }
      const response = await axios.post<MediaRequest | { message: string }>(
        '/api/v1/request',
        {
          mediaId: data?.id,
          tvdbId: tvdbId ?? data?.externalIds.tvdbId,
          mediaType: 'tv',
          is4k,
          ignoreQuota: requestOverrides?.ignoreQuota,
          ...(requestScope !== 'seasons'
            ? { episodeSelection }
            : {
                seasons: settings.currentSettings.partialRequestsEnabled
                  ? selectedSeasons.toSorted((a, b) => a - b)
                  : getAllSeasons().filter(
                      (season) => !requestedSeasons.includes(season)
                    ),
              }),
          ...overrideParams,
        }
      );
      mutate('/api/v1/request?filter=all&take=10&sort=modified&skip=0');

      if (response.data && 'media' in response.data) {
        if (onComplete) {
          onComplete(
            targets.includes('standard')
              ? response.data.media.status
              : response.data.status === MediaRequestStatus.PENDING
                ? MediaStatus.PENDING
                : MediaStatus.PROCESSING
          );
        }
        addToast(
          <span>
            {intl.formatMessage(messages.requestSuccess, {
              title: data?.name,
              strong: (msg: React.ReactNode) => <strong>{msg}</strong>,
            })}
          </span>,
          { appearance: 'success', autoDismiss: true }
        );
      } else if (response.status === 202) {
        // 202: everything selected is already covered, nothing new to request
        addToast(intl.formatMessage(nothingToRequestMessage), {
          appearance: 'info',
          autoDismiss: true,
        });
      }
    } catch (e) {
      addToast(intl.formatMessage(failureMessage(e, messages.requesterror)), {
        appearance: 'error',
        autoDismiss: true,
      });
    } finally {
      requestInFlight.current = false;
      setIsUpdating(false);
      if (onUpdating) {
        onUpdating(false);
      }
    }
  };

  const getAllSeasons = useCallback((): number[] => {
    let allSeasons = (data?.seasons ?? []).filter(
      (season) => season.episodeCount !== 0
    );
    if (!settings.currentSettings.enableSpecialEpisodes) {
      allSeasons = allSeasons.filter((season) => season.seasonNumber > 0);
    }
    return allSeasons.map((season) => season.seasonNumber);
  }, [data?.seasons, settings.currentSettings.enableSpecialEpisodes]);

  useEffect(() => {
    if (initialSeasonSelection !== 'all') {
      setDidApplyInitialSelection(false);
      return;
    }

    if (editRequest || !data || didApplyInitialSelection) {
      return;
    }

    setSelectedSeasons(
      getAllSeasons().filter((season) => !requestedSeasons.includes(season))
    );
    setDidApplyInitialSelection(true);
  }, [
    data,
    didApplyInitialSelection,
    editRequest,
    getAllSeasons,
    initialSeasonSelection,
    requestedSeasons,
  ]);

  const isSelectedSeason = (seasonNumber: number): boolean =>
    selectedSeasons.includes(seasonNumber);

  const toggleSeason = (seasonNumber: number): void => {
    // If this season already has a pending request, don't allow it to be toggled
    if (requestedSeasons.includes(seasonNumber)) {
      return;
    }

    // If there are no more remaining requests available, block toggle
    if (
      quota?.tv.limit &&
      currentlyRemaining <= 0 &&
      !retained.has(seasonNumber) &&
      !isSelectedSeason(seasonNumber)
    ) {
      return;
    }

    if (selectedSeasons.includes(seasonNumber)) {
      setSelectedSeasons(selectedSeasons.filter((sn) => sn !== seasonNumber));
    } else {
      setSelectedSeasons([...selectedSeasons, seasonNumber]);
    }
  };

  const unrequestedSeasons = getAllSeasons().filter(
    (season) => !requestedSeasons.includes(season)
  );

  const toggleAllSeasons = (): void => {
    // If the user has a quota and not enough requests for all seasons, block toggleAllSeasons
    if (
      quota?.tv.limit &&
      budget < cost(unrequestedSeasons) &&
      !isAllSeasons()
    ) {
      return;
    }

    if (
      data &&
      selectedSeasons.length >= 0 &&
      selectedSeasons.length < unrequestedSeasons.length
    ) {
      setSelectedSeasons(unrequestedSeasons);
    } else {
      setSelectedSeasons([]);
    }
  };

  const isAllSeasons = (): boolean => {
    if (!data) {
      return false;
    }
    return (
      selectedSeasons.filter((season) => season !== 0).length ===
      getAllSeasons().filter(
        (season) => !requestedSeasons.includes(season) && season !== 0
      ).length
    );
  };

  const getSeasonRequest = (
    seasonNumber: number
  ): SeasonRequest | undefined => {
    let seasonRequest: SeasonRequest | undefined;

    (mediaInfo?.requests ?? [])
      .filter((request) => matchesSlot(request, is4k) && isOpenRequest(request))
      .forEach((request) => {
        if (!seasonRequest) {
          seasonRequest = request.seasons.find(
            (season) =>
              season.seasonNumber === seasonNumber &&
              season.status !== MediaRequestStatus.COMPLETED
          );
        }
      });

    return seasonRequest;
  };

  // The request list only knows part of the others in a group.
  const stored =
    edited.find((request) => request.id === editRequest?.id) ?? editRequest;
  const isOwner = editRequest && editRequest.requestedBy.id === user?.id;
  const hasSelection =
    requestScope === 'watchAhead'
      ? watchAheadCount >= 1 && watchAheadCount <= 50
      : requestScope === 'episodes'
        ? !!episodeSelection
        : selectedSeasons.length > 0;
  const allSeasonsRequested = unrequestedSeasons.length === 0;

  if (editRequest && alternateRequest) {
    return (
      <Modal
        initialFocus="cancel"
        title={intl.formatMessage(messages.otherVersion, {
          version:
            versionName(requestTarget(alternateRequest)) ??
            String(alternateRequest.id),
        })}
        okText={intl.formatMessage(messages.saveShared)}
        okDisabled={isUpdating}
        onOk={() => updateRequest(false)}
        cancelText={intl.formatMessage(globalMessages.back)}
        onCancel={() => {
          if (!isUpdating) setAlternate(undefined);
        }}
      >
        {intl.formatMessage(messages.otherVersionHint, {
          original:
            versionName(requestTarget(editRequest)) ?? String(editRequest.id),
        })}
      </Modal>
    );
  }

  return data && !error && !data.externalIds.tvdbId && searchModal.show ? (
    <SearchByNameModal
      tvdbId={tvdbId}
      setTvdbId={setTvdbId}
      closeModal={() => setSearchModal({ show: false })}
      onCancel={onCancel}
      modalTitle={intl.formatMessage(
        is4k ? messages.requestseries4ktitle : messages.requestseriestitle
      )}
      modalSubTitle={data.name}
      tmdbId={tmdbId}
      backdrop={`https://image.tmdb.org/t/p/w1920_and_h800_multi_faces/${data?.backdropPath}`}
    />
  ) : (
    <Modal
      stickyActions
      loading={!data && !error}
      backgroundClickable
      onCancel={tvdbId ? () => setSearchModal({ show: true }) : onCancel}
      onOk={() =>
        editRequest
          ? hasPermission(Permission.MANAGE_REQUESTS)
            ? updateRequest(true)
            : updateRequest()
          : sendRequest()
      }
      title={intl.formatMessage(
        editRequest
          ? is4k
            ? messages.pending4krequest
            : messages.pendingrequest
          : is4k
            ? messages.requestseries4ktitle
            : messages.requestseriestitle
      )}
      subTitle={data?.name}
      okText={
        isUpdating
          ? intl.formatMessage(
              editRequest ? globalMessages.saving : globalMessages.requesting
            )
          : editRequest
            ? !hasSelection
              ? intl.formatMessage(messages.cancel)
              : hasPermission(Permission.MANAGE_REQUESTS)
                ? intl.formatMessage(messages.approve)
                : intl.formatMessage(messages.edit)
            : requestScope === 'watchAhead'
              ? intl.formatMessage(
                  is4k
                    ? messages.requestwatchahead4k
                    : messages.requestwatchahead,
                  { count: watchAheadCount }
                )
              : requestScope === 'episodes'
                ? !episodeSelection
                  ? intl.formatMessage(messages.selectseason)
                  : episodeSelection.type === 'after'
                    ? intl.formatMessage(
                        is4k
                          ? messages.requestongoing4k
                          : messages.requestongoing
                      )
                    : intl.formatMessage(
                        is4k
                          ? messages.requestepisodes4k
                          : messages.requestepisodes,
                        { episodeCount }
                      )
                : allSeasonsRequested
                  ? intl.formatMessage(messages.alreadyrequested)
                  : !settings.currentSettings.partialRequestsEnabled
                    ? intl.formatMessage(
                        is4k ? globalMessages.request4k : globalMessages.request
                      )
                    : selectedSeasons.length === 0
                      ? intl.formatMessage(messages.selectseason)
                      : intl.formatMessage(
                          is4k
                            ? messages.requestseasons4k
                            : messages.requestseasons,
                          {
                            seasonCount: selectedSeasons.length,
                          }
                        )
      }
      okDisabled={
        editRequest
          ? false
          : requestScope === 'watchAhead'
            ? watchAheadCount < 1 || watchAheadCount > 50
            : requestScope === 'episodes'
              ? !episodeSelection ||
                (!!quota?.tv.limit &&
                  episodeSeasonCount > (quota.tv.remaining ?? 0) &&
                  !requestOverrides?.ignoreQuota)
              : !settings.currentSettings.partialRequestsEnabled &&
                  quota?.tv.limit &&
                  unrequestedSeasons.length > quota.tv.limit &&
                  !requestOverrides?.ignoreQuota
                ? true
                : allSeasonsRequested ||
                  (settings.currentSettings.partialRequestsEnabled &&
                    selectedSeasons.length === 0)
      }
      okButtonProps={{ 'aria-disabled': isUpdating, 'aria-busy': isUpdating }}
      okButtonType={
        editRequest
          ? settings.currentSettings.partialRequestsEnabled && !hasSelection
            ? 'danger'
            : hasPermission(Permission.MANAGE_REQUESTS)
              ? 'success'
              : 'primary'
          : 'primary'
      }
      cancelText={
        editRequest
          ? intl.formatMessage(globalMessages.close)
          : tvdbId
            ? intl.formatMessage(globalMessages.back)
            : intl.formatMessage(globalMessages.cancel)
      }
      backdrop={`https://image.tmdb.org/t/p/w1920_and_h800_multi_faces/${data?.backdropPath}`}
    >
      {editRequest
        ? isOwner
          ? intl.formatMessage(messages.pendingapproval)
          : intl.formatMessage(messages.requestfrom, {
              username: editRequest?.requestedBy.displayName,
            })
        : null}
      <EditedVersions type="tv" requests={edited} />
      {episodeRequestsEnabled && !editRequest && (
        <div className="mt-5">
          <SegmentedControl<'seasons' | 'episodes' | 'watchAhead'>
            ariaLabel={intl.formatMessage(messages.requestScope)}
            className="[&_button]:px-1.5 [&_button]:text-xs sm:[&_button]:px-3 sm:[&_button]:text-sm [&_span]:overflow-visible [&_span]:whitespace-normal"
            value={requestScope}
            onChange={(scope) => {
              setRequestScope(scope);
              if (scope === 'seasons') {
                setEpisodeSelection(undefined);
              }
            }}
            options={[
              {
                value: 'seasons',
                label: intl.formatMessage(messages.seasonsTab),
              },
              {
                value: 'episodes',
                label: intl.formatMessage(messages.episodesTab),
              },
              {
                value: 'watchAhead',
                label: intl.formatMessage(messages.watchAheadTab),
              },
            ]}
          />
          {requestScope !== 'watchAhead' && (
            <p className="mt-2 text-sm leading-6 text-gray-400">
              {intl.formatMessage(
                requestScope === 'seasons'
                  ? messages.seasonsHint
                  : messages.episodesHint
              )}
            </p>
          )}
        </div>
      )}
      {hasPermission(
        [
          Permission.MANAGE_REQUESTS,
          is4k ? Permission.AUTO_APPROVE_4K : Permission.AUTO_APPROVE,
          is4k ? Permission.AUTO_APPROVE_4K_TV : Permission.AUTO_APPROVE_TV,
        ],
        { type: 'or' }
      ) &&
        !(
          quota?.tv.limit &&
          !settings.currentSettings.partialRequestsEnabled &&
          unrequestedSeasons.length > (quota?.tv.remaining ?? 0)
        ) &&
        requestedSeasons.length < getAllSeasons().length &&
        !editRequest && (
          <div className="mt-6">
            <Alert
              title={intl.formatMessage(messages.requestadmin)}
              type="info"
            />
          </div>
        )}
      {(quota?.tv.limit ?? 0) > 0 && (
        <QuotaDisplay
          mediaType="tv"
          quota={quota?.tv}
          remaining={
            requestScope === 'seasons' &&
            !settings.currentSettings.partialRequestsEnabled &&
            unrequestedSeasons.length > (quota?.tv.remaining ?? 0)
              ? 0
              : currentlyRemaining
          }
          userOverride={
            requestOverrides?.user && requestOverrides.user.id !== user?.id
              ? requestOverrides?.user?.id
              : undefined
          }
          overLimit={
            requestScope === 'seasons' &&
            !settings.currentSettings.partialRequestsEnabled &&
            unrequestedSeasons.length > (quota?.tv.remaining ?? 0)
              ? unrequestedSeasons.length
              : undefined
          }
        />
      )}
      {requestScope === 'seasons' ? (
        <div className="flex flex-col">
          <div className="-mx-4 sm:mx-0">
            <div className="inline-block min-w-full py-2 align-middle">
              <div className="overflow-hidden border border-gray-700 shadow backdrop-blur sm:rounded-lg">
                <table className="min-w-full">
                  <thead>
                    <tr>
                      <th
                        className={`w-16 bg-gray-700/80 px-4 py-3 ${
                          !settings.currentSettings.partialRequestsEnabled &&
                          'hidden'
                        }`}
                      >
                        <span
                          role="checkbox"
                          tabIndex={0}
                          aria-checked={isAllSeasons()}
                          onClick={() => toggleAllSeasons()}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter' || e.key === 'Space') {
                              toggleAllSeasons();
                            }
                          }}
                          className={`relative inline-flex h-5 w-10 flex-shrink-0 cursor-pointer items-center justify-center pt-2 focus:outline-none ${
                            quota?.tv.limit &&
                            budget < cost(unrequestedSeasons) &&
                            !isAllSeasons()
                              ? 'opacity-50'
                              : ''
                          }`}
                        >
                          <span
                            aria-hidden="true"
                            className={`${
                              isAllSeasons() ? 'bg-indigo-500' : 'bg-gray-800'
                            } absolute mx-auto h-4 w-9 rounded-full transition-colors duration-200 ease-in-out`}
                          />
                          <span
                            aria-hidden="true"
                            className={`${
                              isAllSeasons() ? 'translate-x-5' : 'translate-x-0'
                            } absolute left-0 inline-block h-5 w-5 rounded-full border border-gray-200 bg-white shadow transition-transform duration-200 ease-in-out group-focus:border-blue-300 group-focus:ring`}
                          />
                        </span>
                      </th>
                      <th className="bg-gray-700/80 px-1 py-3 text-left text-xs font-medium uppercase leading-4 tracking-wider text-gray-200 md:px-6">
                        {intl.formatMessage(messages.season)}
                      </th>
                      <th className="bg-gray-700/80 px-5 py-3 text-left text-xs font-medium uppercase leading-4 tracking-wider text-gray-200 md:px-6">
                        {intl.formatMessage(messages.numberofepisodes)}
                      </th>
                      <th className="bg-gray-700/80 px-2 py-3 text-left text-xs font-medium uppercase leading-4 tracking-wider text-gray-200 md:px-6">
                        {intl.formatMessage(globalMessages.status)}
                      </th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-gray-700">
                    {data?.seasons
                      .filter(
                        (season) =>
                          season.episodeCount !== 0 &&
                          (settings.currentSettings.enableSpecialEpisodes ||
                            season.seasonNumber !== 0)
                      )
                      .map((season) => {
                        const seasonRequest = getSeasonRequest(
                          season.seasonNumber
                        );
                        const mediaSeason = data?.mediaInfo?.seasons.find(
                          (sn) =>
                            sn.seasonNumber === season.seasonNumber &&
                            sn[is4k ? 'status4k' : 'status'] !==
                              MediaStatus.UNKNOWN &&
                            sn[is4k ? 'status4k' : 'status'] !==
                              MediaStatus.DELETED
                        );
                        const seasonHasActiveEpisodeRequest = (
                          data?.mediaInfo?.requests ?? []
                        ).some(
                          (request) =>
                            matchesSlot(request, is4k) &&
                            isOpenRequest(request) &&
                            request.episodes.some(
                              (episode) =>
                                episode.seasonNumber === season.seasonNumber
                            )
                        );
                        const seasonIsCoveredByAvailability = isVersioned
                          ? requestedSeasons.includes(season.seasonNumber)
                          : isSeasonCoveredForFullRequest(
                              mediaSeason?.[is4k ? 'status4k' : 'status'],
                              seasonHasActiveEpisodeRequest
                            );
                        const seasonHasActiveRequest =
                          !isVersioned &&
                          !!seasonRequest &&
                          !editingSeasons.includes(season.seasonNumber);
                        const seasonIsQuotaBlocked =
                          !!quota?.tv.limit &&
                          currentlyRemaining <= 0 &&
                          !retained.has(season.seasonNumber) &&
                          !isSelectedSeason(season.seasonNumber);
                        return (
                          <tr key={`season-${season.id}`}>
                            <td
                              className={`whitespace-nowrap px-4 py-4 text-sm font-medium leading-5 text-gray-100 ${
                                !settings.currentSettings
                                  .partialRequestsEnabled && 'hidden'
                              }`}
                            >
                              <span
                                role="checkbox"
                                tabIndex={0}
                                data-testid={`season-request-toggle-${season.seasonNumber}`}
                                aria-checked={
                                  seasonIsCoveredByAvailability ||
                                  seasonHasActiveRequest ||
                                  isSelectedSeason(season.seasonNumber)
                                }
                                aria-disabled={
                                  seasonIsCoveredByAvailability ||
                                  seasonHasActiveRequest ||
                                  seasonIsQuotaBlocked
                                }
                                onClick={() =>
                                  toggleSeason(season.seasonNumber)
                                }
                                onKeyDown={(e) => {
                                  if (e.key === 'Enter' || e.key === 'Space') {
                                    toggleSeason(season.seasonNumber);
                                  }
                                }}
                                className={`relative inline-flex h-5 w-10 flex-shrink-0 cursor-pointer items-center justify-center pt-2 focus:outline-none ${
                                  seasonIsCoveredByAvailability ||
                                  seasonIsQuotaBlocked ||
                                  seasonHasActiveRequest
                                    ? 'opacity-50'
                                    : ''
                                }`}
                              >
                                <span
                                  aria-hidden="true"
                                  className={`${
                                    seasonIsCoveredByAvailability ||
                                    seasonHasActiveRequest ||
                                    isSelectedSeason(season.seasonNumber)
                                      ? 'bg-indigo-500'
                                      : 'bg-gray-700'
                                  } absolute mx-auto h-4 w-9 rounded-full transition-colors duration-200 ease-in-out`}
                                />
                                <span
                                  aria-hidden="true"
                                  className={`${
                                    seasonIsCoveredByAvailability ||
                                    seasonHasActiveRequest ||
                                    isSelectedSeason(season.seasonNumber)
                                      ? 'translate-x-5'
                                      : 'translate-x-0'
                                  } absolute left-0 inline-block h-5 w-5 rounded-full border border-gray-200 bg-white shadow transition-transform duration-200 ease-in-out group-focus:border-blue-300 group-focus:ring`}
                                />
                              </span>
                            </td>
                            <td className="whitespace-nowrap px-1 py-4 text-sm font-medium leading-5 text-gray-100 md:px-6">
                              {season.seasonNumber === 0
                                ? intl.formatMessage(globalMessages.specials)
                                : intl.formatMessage(messages.seasonnumber, {
                                    number: season.seasonNumber,
                                  })}
                            </td>
                            <td className="whitespace-nowrap px-5 py-4 text-sm leading-5 text-gray-200 md:px-6">
                              {season.episodeCount}
                            </td>
                            <td className="whitespace-nowrap py-4 pr-2 text-sm leading-5 text-gray-200 md:px-6">
                              {isVersioned ? (
                                <RequestedVersionBadges
                                  media={mediaInfo}
                                  mediaType="tv"
                                  targets={targets}
                                  seasonNumber={season.seasonNumber}
                                />
                              ) : (
                                <>
                                  {!seasonRequest && !mediaSeason && (
                                    <Badge>
                                      {intl.formatMessage(
                                        globalMessages.notrequested
                                      )}
                                    </Badge>
                                  )}
                                  {!mediaSeason &&
                                    seasonRequest?.status ===
                                      MediaRequestStatus.PENDING && (
                                      <Badge badgeType="warning">
                                        {intl.formatMessage(
                                          globalMessages.pending
                                        )}
                                      </Badge>
                                    )}
                                  {((!mediaSeason &&
                                    seasonRequest?.status ===
                                      MediaRequestStatus.APPROVED) ||
                                    mediaSeason?.[
                                      is4k ? 'status4k' : 'status'
                                    ] === MediaStatus.PROCESSING) && (
                                    <Badge badgeType="primary">
                                      {intl.formatMessage(
                                        globalMessages.requested
                                      )}
                                    </Badge>
                                  )}
                                  {mediaSeason?.[
                                    is4k ? 'status4k' : 'status'
                                  ] === MediaStatus.PARTIALLY_AVAILABLE && (
                                    <Badge badgeType="success">
                                      {intl.formatMessage(
                                        globalMessages.partiallyavailable
                                      )}
                                    </Badge>
                                  )}
                                  {mediaSeason?.[
                                    is4k ? 'status4k' : 'status'
                                  ] === MediaStatus.AVAILABLE && (
                                    <Badge badgeType="success">
                                      {intl.formatMessage(
                                        globalMessages.available
                                      )}
                                    </Badge>
                                  )}
                                </>
                              )}
                            </td>
                          </tr>
                        );
                      })}
                  </tbody>
                </table>
              </div>
            </div>
          </div>
        </div>
      ) : requestScope === 'watchAhead' ? (
        <div className="mt-4 space-y-4 rounded-lg border border-gray-700 bg-gray-900/40 p-4">
          <p className="text-sm text-gray-300">
            {intl.formatMessage(messages.watchAheadHint)}
          </p>
          {!user?.jellyfinUsername && (
            <div className="space-y-2">
              <Alert
                type="warning"
                title={intl.formatMessage(messages.watchAheadNotLinked)}
              />
              <Link
                to="/profile/settings/linked-accounts"
                className="inline-flex min-h-[44px] items-center rounded text-sm text-indigo-400 hover:text-indigo-300 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-indigo-400"
              >
                {intl.formatMessage(messages.linkJellyfin)}
              </Link>
            </div>
          )}
          <div>
            <label
              htmlFor="watchAheadCount"
              className="mb-2 block text-sm font-medium text-gray-200"
            >
              {intl.formatMessage(messages.watchAheadCountLabel)}
            </label>
            <input
              id="watchAheadCount"
              type="text"
              inputMode="numeric"
              className="short min-h-[44px]"
              aria-invalid={watchAheadCount < 1 || watchAheadCount > 50}
              aria-describedby={`watch-ahead-limit${watchAheadCount < 1 || watchAheadCount > 50 ? ' watch-ahead-error' : ''}`}
              value={watchAheadCount > 0 ? String(watchAheadCount) : ''}
              onChange={(event) => {
                const digits = event.target.value.replace(/\D/g, '');
                setWatchAheadCount(digits ? Number(digits) : 0);
              }}
            />
            <p
              id="watch-ahead-limit"
              className="mt-2 text-xs leading-5 text-gray-400"
            >
              {intl.formatMessage(messages.bufferLimit)}
            </p>
            <div
              role="group"
              aria-label={intl.formatMessage(messages.bufferPresets)}
              className="mt-3 flex flex-wrap gap-2"
            >
              {[5, 10, 20].map((count) => (
                <button
                  type="button"
                  key={count}
                  aria-pressed={watchAheadCount === count}
                  onClick={() => setWatchAheadCount(count)}
                  className={`min-h-[44px] rounded-lg border px-3 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-indigo-400 ${watchAheadCount === count ? 'border-indigo-500 bg-indigo-500/20 text-indigo-200' : 'border-gray-600 text-gray-300 hover:bg-gray-700'}`}
                >
                  {intl.formatMessage(messages.bufferPreset, { count })}
                </button>
              ))}
            </div>
            {(watchAheadCount < 1 || watchAheadCount > 50) && (
              <p
                id="watch-ahead-error"
                role="alert"
                className="mt-2 text-sm text-red-400"
              >
                {intl.formatMessage(messages.watchAheadCountInvalid)}
              </p>
            )}
          </div>
          <Link
            to="/profile/settings#watch-ahead"
            className="inline-flex min-h-[44px] items-center rounded text-sm text-indigo-400 hover:text-indigo-300 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-indigo-400"
          >
            {intl.formatMessage(messages.bufferDefault)}
          </Link>
        </div>
      ) : (
        <EpisodeSelector
          tmdbId={tmdbId}
          requestStates={episodeRequestStates}
          initialSelection={
            editEpisodeSelection ?? requestedInitialEpisodeSelection
          }
          onChange={onEpisodeSelectionChange}
        />
      )}
      {hasPermission(
        [Permission.REQUEST_ADVANCED, Permission.MANAGE_REQUESTS],
        { type: 'or' }
      ) && (
        <AdvancedRequester
          type="tv"
          tmdbId={tmdbId}
          is4k={is4k}
          fixedServerId={stored?.isServiceRequest ? stored.serverId : undefined}
          automaticVersions={
            editRequest ? undefined : routing.automaticVersions
          }
          isAnime={
            data
              ? isAnimeMedia({
                  genres: data.genres,
                  original_language: data.originalLanguage,
                  origin_country: data.originCountry,
                  keywords: data.keywords,
                })
              : false
          }
          quota={quota}
          onChange={(overrides) => setRequestOverrides(overrides)}
          requestUser={draft?.user ?? editRequest?.requestedBy}
          requestId={editRequest?.id}
          defaultOverrides={
            draft ??
            (stored
              ? {
                  folder: stored.rootFolder,
                  profile: stored.profileId,
                  server: stored.serverId,
                  language: stored.languageProfileId,
                  metadataLanguage: stored.metadataLanguageId,
                  tags: stored.tags,
                }
              : undefined)
          }
        />
      )}
    </Modal>
  );
};

export default TvRequestModal;
