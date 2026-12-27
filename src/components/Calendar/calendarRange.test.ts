import { calendarKey } from '@app/hooks/useCalendar';
import type { CalendarItem } from '@shared/interfaces/api/calendarInterfaces';
import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import { calendarRange, sortByLocalDay } from './calendarUtils';

const timeZone = process.env.TZ;

const requestedRange = (zone: string) => {
  process.env.TZ = zone;
  const range = calendarRange(new Date(2026, 7, 1, 12), 'agenda');
  const url = calendarKey({ ...range, scope: 'mine' });
  const params = new URLSearchParams(url.split('?')[1]);
  return { range, start: params.get('start')!, end: params.get('end')! };
};

describe('calendar range', () => {
  afterEach(() => {
    if (timeZone === undefined) delete process.env.TZ;
    else process.env.TZ = timeZone;
  });

  it('asks for whole local days', () => {
    for (const [zone, start] of [
      ['Asia/Tokyo', '2026-08-01T00:00:00+09:00'],
      ['America/New_York', '2026-08-01T00:00:00-04:00'],
      ['Asia/Kolkata', '2026-08-01T00:00:00+05:30'],
      ['UTC', '2026-08-01T00:00:00+00:00'],
    ]) {
      const asked = requestedRange(zone);
      assert.equal(asked.start, start);
      assert.equal(Date.parse(asked.start), asked.range.start.getTime());
      assert.equal(Date.parse(asked.end), asked.range.end.getTime());
    }
  });

  it('lists the evening before an all-day entry of the next day', () => {
    process.env.TZ = 'America/New_York';
    const movie = { id: 1, startsAt: '2026-08-02', allDay: true };
    const episode = { id: 2, startsAt: '2026-08-02T01:00:00.000Z' };
    const sorted = sortByLocalDay([movie, episode] as CalendarItem[]);
    assert.deepEqual(
      sorted.map((item) => item.id),
      [2, 1]
    );
  });
});
