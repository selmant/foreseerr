import type { LibraryShelf } from '@shared/interfaces/api/libraryInterfaces';
import axios from 'axios';
import { useSWRConfig } from 'swr';

/** Jellyfin failures can arrive with HTTP 200. Let SWR retain its previous
 * successful data and expose the error to Retry. A partial shelf response is
 * still usable, and explicit access changes must always replace cached data. */
export const libraryFetch = async <
  T extends { code?: string; shelves?: LibraryShelf[] },
>(
  url: string,
  fetcher?: (url: string) => unknown
): Promise<T> => {
  const data = fetcher
    ? ((await fetcher(url)) as T)
    : (await axios.get<T>(url)).data;
  if (
    data.code === 'server_unreachable' &&
    !data.shelves?.some((shelf) => shelf.items.length)
  ) {
    throw new Error('Jellyfin server unreachable');
  }
  return data;
};

export const useLibraryFetch = () => {
  const { fetcher } = useSWRConfig();
  return <T extends { code?: string; shelves?: LibraryShelf[] }>(url: string) =>
    libraryFetch<T>(url, fetcher);
};
