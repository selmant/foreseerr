import useRequestTargets from '@app/hooks/useRequestTargets';
import useToasts from '@app/hooks/useToasts';
import globalMessages from '@app/i18n/globalMessages';
import { isAvailable } from '@app/utils/serviceRequestStatus';
import { MediaStatus } from '@shared/constants/media';
import { useEffect } from 'react';
import { useIntl } from 'react-intl';
import useSWRInfinite from 'swr/infinite';
import useSettings from './useSettings';
import { Permission, useUser } from './useUser';

export interface BaseSearchResult<T> {
  page: number;
  totalResults?: number;
  totalPages?: number;
  hasMore?: boolean;
  results: T[];
}

interface BaseMedia {
  id: number;
  mediaType?: string;
  mediaInfo?: {
    status: MediaStatus;
    hasActiveRequest?: boolean;
  };
  hasActiveRequest?: boolean;
}

interface DiscoverResult<T, S> {
  isLoadingInitialData: boolean;
  isLoadingMore: boolean;
  fetchMore: () => void;
  isEmpty: boolean;
  isReachingEnd: boolean;
  error: unknown;
  /** Includes refresh/page errors even when previously loaded titles remain. */
  loadError: unknown;
  titles: T[];
  firstResultData?: BaseSearchResult<T> & S;
  mutate?: () => void;
}

const extraEncodes: [RegExp, string][] = [
  [/'/g, '%27'],
  [/\(/g, '%28'],
  [/\)/g, '%29'],
  [/!/g, '%21'],
  [/\*/g, '%2A'],
];

/**
 * Encode text for a query value. The API refuses a value with any reserved
 * character in it, including those `encodeURIComponent` keeps and the `+`,
 * `:`, `,` and `$` axios `params` writes, so typed text goes through here.
 */
export const encodeURIExtraParams = (string: string): string => {
  let finalString = encodeURIComponent(string);

  extraEncodes.forEach((encode) => {
    finalString = finalString.replace(encode[0], encode[1]);
  });

  return finalString;
};

/**
 * Provider list pages (Trakt, AniList, Simkl, MDBList, Plex watchlist) show
 * every title the source lists. Their tiles carry `mediaInfo` for API
 * clients, so keep the library-status filters off to show what they always
 * have; `hideRequested` still applies through `hasActiveRequest`.
 */
export const providerListFilters = {
  hideAvailable: false,
  hideBlocklisted: false,
};

/** Movie and series IDs occupy separate TMDB namespaces. Keep the first
 * occurrence of each title across pages, in the provider's order. */
export function uniqueDiscoverTitles<T extends BaseMedia>(
  pages: BaseSearchResult<T>[]
): T[] {
  const seen = new Set<string>();
  const titles: T[] = [];
  for (const page of pages) {
    for (const result of page.results) {
      const key = `${result.mediaType ?? ''}:${result.id}`;
      if (seen.has(key)) continue;
      seen.add(key);
      titles.push(result);
    }
  }
  return titles;
}

const useDiscover = <
  T extends BaseMedia,
  S = Record<string, never>,
  O = Record<string, unknown>,
>(
  endpoint: string,
  options?: O,
  { hideAvailable = true, hideBlocklisted = true, hideRequested = true } = {}
): DiscoverResult<T, S> => {
  const settings = useSettings();
  const { hasPermission } = useUser();
  const targets = {
    movie: useRequestTargets('movie'),
    tv: useRequestTargets('tv'),
  };
  const { addToast } = useToasts();
  const intl = useIntl();
  const optionsKey = JSON.stringify(options ?? {});
  const { data, error, size, setSize, isValidating, mutate } = useSWRInfinite<
    BaseSearchResult<T> & S
  >(
    (pageIndex: number, previousPageData) => {
      if (!endpoint) {
        return null;
      }

      if (previousPageData) {
        if (typeof previousPageData.hasMore === 'boolean') {
          if (!previousPageData.hasMore) {
            return null;
          }
        } else if (
          previousPageData.totalPages != null &&
          pageIndex + 1 > previousPageData.totalPages
        ) {
          return null;
        }
      }

      const params: Record<string, unknown> = {
        page: pageIndex + 1,
        ...options,
      };

      const finalQueryString = Object.keys(params)
        .map(
          (paramKey) =>
            `${paramKey}=${encodeURIExtraParams(params[paramKey] as string)}`
        )
        .join('&');

      return `${endpoint}?${finalQueryString}`;
    },
    {
      initialSize: 3,
      revalidateFirstPage: false,
      dedupingInterval: 30000,
      revalidateOnFocus: false,
    }
  );

  useEffect(() => {
    setSize(1);
  }, [endpoint, optionsKey, setSize]);

  const isLoadingInitialData = !data && !error;
  const isLoadingMore =
    isLoadingInitialData ||
    (size > 0 &&
      !!data &&
      typeof data[size - 1] === 'undefined' &&
      isValidating);

  const fetchMore = () => {
    setSize(size + 1);
  };

  let titles = uniqueDiscoverTitles<T>(data ?? []);

  if (settings.currentSettings.hideAvailable && hideAvailable) {
    titles = titles.filter(
      (i) =>
        !(i.mediaType === 'movie' || i.mediaType === 'tv') ||
        !isAvailable(i.mediaInfo, targets[i.mediaType])
    );
  }

  if (
    settings.currentSettings.hideBlocklisted &&
    hideBlocklisted &&
    hasPermission(Permission.MANAGE_BLOCKLIST)
  ) {
    titles = titles.filter(
      (i) =>
        !(i.mediaType === 'movie' || i.mediaType === 'tv') ||
        i.mediaInfo?.status !== MediaStatus.BLOCKLISTED
    );
  }

  if (settings.currentSettings.hideRequested && hideRequested) {
    titles = titles.filter(
      (item) =>
        !(item.mediaType === 'movie' || item.mediaType === 'tv') ||
        !(item.mediaInfo?.hasActiveRequest || item.hasActiveRequest)
    );
  }

  const isEmpty = !isLoadingInitialData && titles?.length === 0;
  const lastPageData = data?.[data.length - 1];
  const isReachingEnd =
    isEmpty ||
    (!!lastPageData && lastPageData.results.length === 0) ||
    (!!lastPageData &&
      (typeof lastPageData.hasMore === 'boolean'
        ? !lastPageData.hasMore
        : !!data &&
          lastPageData.totalPages != null &&
          data.length >= lastPageData.totalPages));

  useEffect(() => {
    if (error && titles.length) {
      addToast(intl.formatMessage(globalMessages.error), {
        appearance: 'error',
        autoDismiss: true,
      });
    }
  }, [data, error, addToast, intl, titles.length]);

  return {
    isLoadingInitialData,
    isLoadingMore,
    fetchMore,
    isEmpty,
    isReachingEnd,
    error: error && titles.length ? null : error,
    loadError: error,
    titles,
    firstResultData: data?.[0],
    mutate,
  };
};

export default useDiscover;
