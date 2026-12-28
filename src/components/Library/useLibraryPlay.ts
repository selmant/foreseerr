import {
  handleLibraryPlayClick,
  navigatePlayFallback,
  playFirst,
  shouldNavigatePlayFallback,
} from '@app/components/Library/libraryPlayAction';
import { usePlayInApp } from '@app/context/foreseerrPlayer';
import type {
  LibraryItemInspectorResponse,
  LibraryTitle,
} from '@shared/interfaces/api/libraryInterfaces';
import axios from 'axios';
import { useCallback } from 'react';

const useLibraryPlay = () => {
  const play = usePlayInApp();

  const playItem = useCallback(
    async (
      event: { preventDefault: () => void },
      item: LibraryTitle,
      onNeedInspector?: (item: LibraryTitle) => void
    ) => {
      const first = playFirst(item.versions, item.playItemId, item.mediaUrl);
      let itemId = first.itemId;
      let fallbackUrl = first.url ?? '';
      let label = item.subtitle || item.title;
      let alreadyPreventedDefault = false;

      if (!itemId && item.mediaType === 'tv') {
        // Inspector lookup is async; stop the overview <a href> until we know
        // the concrete episode URL.
        event.preventDefault();
        alreadyPreventedDefault = true;
        const inspectorId =
          item.inspectorItemId ?? item.jellyfinSeriesId ?? item.jellyfinItemId;
        try {
          const { data } = await axios.get<LibraryItemInspectorResponse>(
            `/api/v1/library/items/${inspectorId}`
          );
          const next = playFirst(
            data.versions,
            data.playItemId,
            data.playUrl ?? data.mediaUrl
          );
          itemId = next.itemId;
          fallbackUrl = next.url ?? fallbackUrl;
          label = data.subtitle || data.title || label;
        } catch {
          onNeedInspector?.(item);
          return false;
        }
      }

      if (!itemId) {
        // Show the details instead of following the card's Jellyfin link,
        // which the app would open in the browser.
        if (onNeedInspector) {
          event.preventDefault();
          onNeedInspector(item);
        }
        return false;
      }

      if (!fallbackUrl) {
        fallbackUrl = item.mediaUrl ?? '';
      }

      const admitted = handleLibraryPlayClick(event, play, {
        provider: 'jellyfin',
        itemId,
        fallbackUrl,
        label,
        quality: 'standard',
      });

      if (
        shouldNavigatePlayFallback(
          admitted,
          alreadyPreventedDefault,
          fallbackUrl
        )
      ) {
        navigatePlayFallback(fallbackUrl);
        return true;
      }

      return admitted;
    },
    [play]
  );

  return { play, playItem };
};

export default useLibraryPlay;
