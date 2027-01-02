import Button from '@app/components/Common/Button';
import { useMediaActionCapabilities } from '@app/hooks/useMediaActions';
import useToasts from '@app/hooks/useToasts';
import defineMessages from '@app/utils/defineMessages';
import { invalidateMediaActionCaches } from '@app/utils/mediaActionInvalidation';
import {
  failedProviderLabels,
  writeSucceeded,
  type MediaActionWriteResponse,
} from '@app/utils/mediaActions';
import {
  ArrowPathIcon,
  CheckBadgeIcon as CheckBadgeOutline,
} from '@heroicons/react/24/outline';
import { CheckBadgeIcon as CheckBadgeSolid } from '@heroicons/react/24/solid';
import type { LibrarySeasonEpisodesResponse } from '@shared/interfaces/api/libraryInterfaces';
import axios from 'axios';
import { useCallback, useState } from 'react';
import { useIntl } from 'react-intl';
import { mutate as globalMutate } from 'swr';

const messages = defineMessages(
  'components.Library.LibraryEpisodeWatchToggle',
  {
    markWatched: 'Mark episode watched',
    markUnwatched: 'Mark episode unwatched',
    actionFailed: 'Could not update episode watch status.',
    actionPartial: 'Updated, but {providers} could not be synchronized.',
  }
);

interface LibraryEpisodeWatchToggleProps {
  tmdbId: number;
  jellyfinItemId: string;
  seasonNumber: number;
  episodeNumber: number;
  watched: boolean;
  episodesKey: string;
  onLocalChange: (watched: boolean | undefined) => void;
  episodeLabel?: string;
}

const LibraryEpisodeWatchToggle = ({
  tmdbId,
  jellyfinItemId,
  seasonNumber,
  episodeNumber,
  watched,
  episodesKey,
  onLocalChange,
  episodeLabel,
}: LibraryEpisodeWatchToggleProps) => {
  const intl = useIntl();
  const { addToast } = useToasts();
  const { data: capabilities } = useMediaActionCapabilities();
  const [busy, setBusy] = useState(false);
  const toggle = useCallback(async () => {
    if (!capabilities?.episode.watched || busy) {
      return;
    }
    const nextWatched = !watched;
    onLocalChange(nextWatched);
    setBusy(true);
    try {
      const action = nextWatched ? 'watched' : 'unwatched';
      const response = await axios.post<MediaActionWriteResponse>(
        `/api/v1/media-actions/tv/${tmdbId}/seasons/${seasonNumber}/episodes/${episodeNumber}/${action}`,
        { jellyfinItemId }
      );
      if (!writeSucceeded(response.data)) {
        throw new Error('Episode watch update failed');
      }
      if (response.data.outcome === 'partial') {
        addToast(
          intl.formatMessage(messages.actionPartial, {
            providers:
              failedProviderLabels(response.data.providers) || 'a provider',
          }),
          {
            appearance: 'warning',
            autoDismiss: true,
          }
        );
      }
      // A partial write may have succeeded only on a tracking service.
      // Keep Jellyfin as the authority for the Library episode list.
      if (
        response.data.providers.some((p) => p.provider === 'jellyfin' && p.ok)
      ) {
        await globalMutate<LibrarySeasonEpisodesResponse>(
          episodesKey,
          (season) =>
            season && {
              ...season,
              episodes: season.episodes.map((episode) =>
                episode.jellyfinItemId === jellyfinItemId
                  ? {
                      ...episode,
                      watched: nextWatched,
                      progressPercent: 0,
                      startPositionTicks: 0,
                    }
                  : episode
              ),
            },
          { revalidate: false }
        );
      }
      // This already refreshes the season status, inspector and episode list.
      // A failed refresh must not report a successful write as failed.
      await invalidateMediaActionCaches({
        mediaType: 'tv',
        tmdbId,
        tvId: tmdbId,
        seasonNumber,
      }).catch(() => undefined);
    } catch {
      addToast(intl.formatMessage(messages.actionFailed), {
        appearance: 'error',
        autoDismiss: true,
      });
    } finally {
      onLocalChange(undefined);
      setBusy(false);
    }
  }, [
    addToast,
    busy,
    capabilities?.episode.watched,
    episodeNumber,
    episodesKey,
    intl,
    jellyfinItemId,
    watched,
    onLocalChange,
    seasonNumber,
    tmdbId,
  ]);

  if (!capabilities?.episode.watched) {
    return null;
  }

  return (
    <Button
      buttonType="ghost"
      buttonSize="sm"
      className="min-h-11 min-w-11 shrink-0"
      aria-disabled={busy}
      aria-busy={busy}
      aria-pressed={watched}
      aria-label={[
        watched
          ? intl.formatMessage(messages.markUnwatched)
          : intl.formatMessage(messages.markWatched),
        episodeLabel,
      ]
        .filter(Boolean)
        .join(': ')}
      onClick={toggle}
    >
      {busy ? (
        <ArrowPathIcon
          aria-hidden
          className="h-4 w-4 animate-spin motion-reduce:animate-none"
        />
      ) : watched ? (
        <CheckBadgeSolid className="h-4 w-4 text-emerald-400" />
      ) : (
        <CheckBadgeOutline className="h-4 w-4" />
      )}
    </Button>
  );
};

export default LibraryEpisodeWatchToggle;
