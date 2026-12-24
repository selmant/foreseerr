import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { formatDiscoverDateInput } from './dateInput';

describe('formatDiscoverDateInput', () => {
  it('zero-pads dates emitted by the datepicker', () => {
    assert.equal(formatDiscoverDateInput('2026-1-1'), '2026-01-01');
  });

  it('keeps ISO dates and empty values as-is', () => {
    assert.equal(formatDiscoverDateInput('2026-01-01'), '2026-01-01');
    assert.equal(formatDiscoverDateInput(''), undefined);
    assert.equal(formatDiscoverDateInput(null), undefined);
  });

  it('formats Date objects as UTC ISO dates', () => {
    assert.equal(
      formatDiscoverDateInput(new Date('2026-01-01T00:00:00Z')),
      '2026-01-01'
    );
    assert.equal(formatDiscoverDateInput(new Date('invalid')), undefined);
  });
});
