import type {
  CalendarMediaType,
  CalendarResponse,
  CalendarScope,
  CalendarSource,
} from '@shared/interfaces/api/calendarInterfaces';
import { toCalendarDateKey } from '@shared/lib/releases/calendarDateKey';
import useSWR from 'swr';

export interface CalendarQuery {
  start: Date;
  end: Date;
  scope: CalendarScope;
  mediaType?: CalendarMediaType;
  source?: CalendarSource;
  is4k?: boolean;
  includeEpisodes?: boolean;
}

/**
 * The start of a local day with its UTC offset: the server reads a bare date
 * as UTC midnight, which cuts hours off the viewer's first or last day.
 */
const dayStart = (date: Date) => {
  const offset = -date.getTimezoneOffset();
  const pad = (value: number) => String(value).padStart(2, '0');
  const hours = pad(Math.floor(Math.abs(offset) / 60));
  const minutes = pad(Math.abs(offset) % 60);
  return `${toCalendarDateKey(date)}T00:00:00${offset < 0 ? '-' : '+'}${hours}:${minutes}`;
};

export const calendarKey = ({
  start,
  end,
  scope,
  mediaType,
  source,
  is4k,
  includeEpisodes = true,
}: CalendarQuery) => {
  const parameters = new URLSearchParams({
    start: dayStart(start),
    end: dayStart(end),
    scope,
    includeEpisodes: String(includeEpisodes),
  });

  if (mediaType) parameters.set('mediaType', mediaType);
  if (source) parameters.set('source', source);
  if (is4k) parameters.set('is4k', 'true');

  return `/api/v1/calendar?${parameters.toString()}`;
};

const useCalendar = (query: CalendarQuery) =>
  useSWR<CalendarResponse>(calendarKey(query));

export default useCalendar;
