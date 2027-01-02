import { prepareFilterValues } from '@app/components/Discover/constants';
import { discoverDefaultsRequestExtras } from '@app/components/Discover/mergeFilterDefaults';
import type { ParsedUrlQuery } from 'querystring';

export const traktMediaType = (type: unknown, recommendations: boolean) => {
  if (type === 'movie' || type === 'tv' || type === 'anime' || type === 'all') {
    return type;
  }
  if (recommendations && type === 'upcoming') return 'upcoming';
  return recommendations ? 'recommended' : 'all';
};

export function prepareTraktDiscoverOptions(
  query: ParsedUrlQuery,
  extraKeys: string[] = [],
  userId?: number,
  recommendations = false
): Record<string, string> {
  const options: Record<string, string> = {
    ...discoverDefaultsRequestExtras(userId),
  };

  const type = traktMediaType(query.type, recommendations);
  if (recommendations || type !== 'all') {
    options.type = type;
  }
  if (query.ignoreCollected === 'true' || query.ignoreCollected === 'false') {
    options.ignoreCollected = query.ignoreCollected;
  }
  if (
    query.ignoreWatchlisted === 'true' ||
    query.ignoreWatchlisted === 'false'
  ) {
    options.ignoreWatchlisted = query.ignoreWatchlisted;
  }
  if (query.hideUnmapped === 'true' || query.hideUnmapped === 'false') {
    options.hideUnmapped = query.hideUnmapped;
  }
  if (query.ignoreWatched === 'true') {
    options.ignoreWatched = 'true';
  } else if (query.ignoreWatched === 'false') {
    options.ignoreWatched = 'false';
  }

  for (const key of extraKeys) {
    const value = query[key];
    if (typeof value === 'string' && value) {
      options[key] = value;
    }
  }

  const filters = prepareFilterValues(query);
  for (const [key, value] of Object.entries(filters)) {
    if (
      typeof value === 'string' &&
      value &&
      key !== 'ignoreWatched' &&
      key !== 'ignoreCollected' &&
      key !== 'ignoreWatchlisted' &&
      key !== 'hideUnmapped'
    ) {
      options[key] = value;
    }
  }

  return options;
}
