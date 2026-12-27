/**
 * The cron expression for "every `hours` hours". The hour field starts over
 * each day, so a step of more than a day has to count days instead.
 */
export const hoursSchedule = (hours: number): string =>
  hours > 24 ? `0 0 0 */${hours / 24} * *` : `0 0 */${hours} * * *`;
