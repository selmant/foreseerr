import Button from '@app/components/Common/Button';
import { useMediaActionCapabilities } from '@app/hooks/useMediaActions';
import useToasts from '@app/hooks/useToasts';
import defineMessages from '@app/utils/defineMessages';
import {
  invalidateMediaActionCaches,
  mediaActionSeasonStatusKey,
} from '@app/utils/mediaActionInvalidation';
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
import axios from 'axios';
import { useCallback, useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { mutate as globalMutate } from 'swr';

const messages = defineMessages(
  'components.Library.LibraryEpisodeWatchToggle',
  {
    markWatched: 'Mark episode watched',
    markUnwatched: 'Mark episode unwatched',
    actionFailed: 'Could not update episode watch status.',
    actionPartial: 'Updated, but {providers} could not be synchronized.',
    signInAgain:
      'Sign out and sign in with your Silo account again to mark episodes here.',
  }
);

interface LibraryEpisodeWatchToggleProps {
  /**
   * Silo: mark through `/api/v1/library/items/{id}/watched` as the user's
   * Silo profile, instead of media actions.
   */
  viaLibrary?: boolean;
  tmdbId?: number;
  jellyfinItemId: string;
  seasonNumber: number;
  episodeNumber: number;
  watched: boolean;
  episodesKey: string;
  onLocalChange?: (watched: boolean) => void;
  episodeLabel?: string;
}

const LibraryEpisodeWatchToggle = ({
  viaLibrary = false,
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
  const canMark =
    viaLibrary || Boolean(tmdbId && capabilities?.episode.watched);
  const [busy, setBusy] = useState(false);
  const [localWatched, setLocalWatched] = useState(watched);

  useEffect(() => {
    setLocalWatched(watched);
  }, [watched]);

  const toggle = useCallback(async () => {
    if (!canMark || busy) {
      return;
    }
    const nextWatched = !localWatched;
    const previous = localWatched;
    setLocalWatched(nextWatched);
    onLocalChange?.(nextWatched);
    setBusy(true);
    try {
      if (viaLibrary) {
        const url = `/api/v1/library/items/${encodeURIComponent(jellyfinItemId)}/watched`;
        await (nextWatched ? axios.post(url) : axios.delete(url));
        await globalMutate(episodesKey);
        return;
      }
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
      await globalMutate(episodesKey);
      if (tmdbId) {
        await invalidateMediaActionCaches({
          mediaType: 'tv',
          tmdbId,
          tvId: tmdbId,
          seasonNumber,
        });
        await globalMutate(mediaActionSeasonStatusKey(tmdbId, seasonNumber));
      }
    } catch (e) {
      setLocalWatched(previous);
      onLocalChange?.(previous);
      const code = axios.isAxiosError(e)
        ? (e.response?.data as { code?: string } | undefined)?.code
        : undefined;
      addToast(
        intl.formatMessage(
          code === 'silo_sign_in_required'
            ? messages.signInAgain
            : messages.actionFailed
        ),
        {
          appearance: 'error',
          autoDismiss: true,
        }
      );
    } finally {
      setBusy(false);
    }
  }, [
    addToast,
    busy,
    canMark,
    episodeNumber,
    episodesKey,
    intl,
    jellyfinItemId,
    localWatched,
    onLocalChange,
    seasonNumber,
    tmdbId,
    viaLibrary,
  ]);

  if (!canMark) {
    return null;
  }

  return (
    <Button
      buttonType="ghost"
      buttonSize="sm"
      className="min-h-11 min-w-11 shrink-0"
      aria-disabled={busy}
      aria-busy={busy}
      aria-pressed={localWatched}
      aria-label={[
        localWatched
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
      ) : localWatched ? (
        <CheckBadgeSolid className="h-4 w-4 text-emerald-400" />
      ) : (
        <CheckBadgeOutline className="h-4 w-4" />
      )}
    </Button>
  );
};

export default LibraryEpisodeWatchToggle;
