import {
  LIBRARY_DENSITY_KEY,
  parseLibraryBrowseQuery,
  parseLibraryDensity,
  serializeLibraryBrowseQuery,
  type LibraryDensity,
  type ParsedLibraryBrowseQuery,
} from '@shared/lib/libraryBrowseQuery';
import type { ParsedUrlQuery } from 'querystring';

export const LIBRARY_BROWSE = '/library/browse';
export const LIBRARY_PAGE_SIZE = 24;

export type LibraryBrowsePageState = ParsedLibraryBrowseQuery & {
  density: LibraryDensity;
};

const fromQueryRecord = (query: ParsedUrlQuery): Record<string, unknown> => {
  const record: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(query)) {
    record[key] = value;
  }
  return record;
};

export const readStoredDensity = (): LibraryDensity => {
  if (typeof window === 'undefined') {
    return 'comfortable';
  }
  try {
    return parseLibraryDensity(
      window.localStorage.getItem(LIBRARY_DENSITY_KEY)
    );
  } catch {
    return 'comfortable';
  }
};

export const storeDensity = (density: LibraryDensity) => {
  if (typeof window === 'undefined') {
    return;
  }
  try {
    window.localStorage.setItem(LIBRARY_DENSITY_KEY, density);
  } catch {
    // ignore quota / private mode
  }
};

export const browseStateFromQuery = (
  query: ParsedUrlQuery
): LibraryBrowsePageState => {
  const parsed = parseLibraryBrowseQuery(fromQueryRecord(query));
  const density =
    query.density != null
      ? parseLibraryDensity(query.density)
      : readStoredDensity();
  return { ...parsed, density };
};

export const browseStateFromParams = (params: URLSearchParams) =>
  browseStateFromQuery({
    ...Object.fromEntries(params),
    genre: params.getAll('genre'),
    audioLanguage: params.getAll('audioLanguage'),
  });

export const serializeBrowseState = (
  state: LibraryBrowsePageState
): URLSearchParams => {
  const params = serializeLibraryBrowseQuery(state);
  if (state.density === 'compact') {
    params.set('density', 'compact');
  }
  return params;
};

/** Browse API query only. Density is a client layout flag and 400s OpenAPI. */
export const serializeBrowseApiQuery = (
  state: LibraryBrowsePageState
): URLSearchParams => serializeLibraryBrowseQuery(state);

export const libraryBrowseApiPath = (state: LibraryBrowsePageState): string => {
  const params = serializeBrowseApiQuery(state);
  params.set('take', String(state.take));
  params.set('skip', String(state.skip));
  // OpenAPI's reserved-character validation requires %20 rather than + for spaces.
  return `/api/v1/library/browse?${params.toString().replace(/\+/g, '%20')}`;
};

/** Changing the search or filters always starts at the first page. */
export const libraryBrowsePath = (state: LibraryBrowsePageState): string => {
  const params = serializeBrowseState({
    ...state,
    skip: 0,
    take: LIBRARY_PAGE_SIZE,
  }).toString();
  return params ? `${LIBRARY_BROWSE}?${params}` : LIBRARY_BROWSE;
};

export const LIBRARY_SCROLL_KEY = 'foreseer.library.browse.scroll';

export const storeBrowseScroll = (locationKey: string, scrollY: number) => {
  try {
    window.sessionStorage.setItem(
      LIBRARY_SCROLL_KEY,
      JSON.stringify({ locationKey, scrollY })
    );
  } catch {
    // ignore
  }
};

export const restoreBrowseScroll = (
  locationKey: string
): number | undefined => {
  try {
    const raw = window.sessionStorage.getItem(LIBRARY_SCROLL_KEY);
    if (!raw) {
      return undefined;
    }
    window.sessionStorage.removeItem(LIBRARY_SCROLL_KEY);
    const saved = JSON.parse(raw);
    return saved?.locationKey === locationKey && Number.isFinite(saved.scrollY)
      ? saved.scrollY
      : undefined;
  } catch {
    return undefined;
  }
};
