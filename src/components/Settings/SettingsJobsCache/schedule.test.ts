import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { hoursSchedule } from './schedule';

describe('hoursSchedule', () => {
  it('steps through the hours of a day', () => {
    assert.equal(hoursSchedule(1), '0 0 */1 * * *');
    assert.equal(hoursSchedule(12), '0 0 */12 * * *');
    assert.equal(hoursSchedule(24), '0 0 */24 * * *');
  });

  it('steps through days for more than one', () => {
    assert.equal(hoursSchedule(48), '0 0 0 */2 * *');
    assert.equal(hoursSchedule(72), '0 0 0 */3 * *');
  });
});
