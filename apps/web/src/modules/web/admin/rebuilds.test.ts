import { describe, expect, it } from 'vitest';
import { rebuildErrors, rebuildPollInterval, todayIn } from './RebuildsPanel';

describe('session rebuild form (DT5a A12)', () => {
  it('refuses a last day after today, and a first day after the last', () => {
    expect(rebuildErrors('2026-10-01', '2026-10-30', '2026-10-28')).toEqual({
      to: 'The last day cannot be after today.',
    });
    expect(rebuildErrors('2026-10-10', '2026-10-05', '2026-10-28')).toEqual({
      from: 'The first day cannot be after the last day.',
    });
    expect(rebuildErrors('', '', '2026-10-28')).toEqual({
      from: 'Choose the first day.',
      to: 'Choose the last day.',
    });
    expect(rebuildErrors('2026-10-05', '2026-10-05', '2026-10-28')).toEqual({});
  });

  it("reads today in the property's time zone", () => {
    const instant = new Date('2026-10-28T23:30:00Z');
    expect(todayIn('UTC', instant)).toBe('2026-10-28');
    expect(todayIn('Asia/Tokyo', instant)).toBe('2026-10-29');
  });

  it('polls every 5 seconds only while a rebuild is queued or running', () => {
    expect(rebuildPollInterval([{ status: 'queued' }])).toBe(5000);
    expect(rebuildPollInterval([{ status: 'done' }, { status: 'running' }])).toBe(5000);
    expect(rebuildPollInterval([{ status: 'done' }, { status: 'failed' }])).toBe(false);
    expect(rebuildPollInterval(undefined)).toBe(false);
  });
});
