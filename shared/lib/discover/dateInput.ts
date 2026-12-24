/**
 * Normalize a datepicker value to the ISO `YYYY-MM-DD` string the API expects.
 *
 * `@seerr-team/react-tailwindcss-datepicker` builds a clicked day as
 * `YYYY-M-D` (e.g. `2026-1-1`), which `new Date(value)` and the discover
 * routes reject.
 */
export const formatDiscoverDateInput = (
  value: string | Date | null | undefined
): string | undefined => {
  if (!value) {
    return undefined;
  }

  if (value instanceof Date) {
    return Number.isNaN(value.getTime())
      ? undefined
      : value.toISOString().slice(0, 10);
  }

  const match = /^(\d{4})-(\d{1,2})-(\d{1,2})$/.exec(value);
  if (!match) {
    return value;
  }

  return `${match[1]}-${match[2].padStart(2, '0')}-${match[3].padStart(2, '0')}`;
};
