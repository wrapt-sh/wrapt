import { describe, expect, it } from 'vitest';
import { niceTicks, nearestIndex, thinLabels, yDomain } from './scale';

const ACTIVATION = [24.1, 24.6, 25.0, 24.8, 25.3, 25.1, 25.6, 25.9, 26.2, 30.4, 32.1, 33.6];

describe('niceTicks', () => {
  it('covers the range with round steps starting at the low end', () => {
    const t = niceTicks(0, 4659, 4);
    expect(t[0]).toBe(0);
    expect(t[t.length - 1]).toBeGreaterThanOrEqual(4659);
    const step = (t[1] as number) - (t[0] as number);
    expect([1000, 2000, 500, 5000]).toContain(step);
  });

  it('does not fail on a flat range', () => {
    expect(niceTicks(0, 0, 4).length).toBeGreaterThan(1);
  });
});

describe('niceTicks (mockup values)', () => {
  it('gives the mockup ticks for its activation series (min 20)', () => {
    expect(niceTicks(20, Math.max(...ACTIVATION) * 1.04, 4)).toEqual([20, 25, 30, 35]);
  });

  it('matches the mockup for a counts series from zero', () => {
    // WAW: max 298 * 1.04 = 309.9 -> step 100? raw 77.5, mag 10, e 7.75 -> 100
    expect(niceTicks(0, 298 * 1.04, 4)).toEqual([0, 100, 200, 300, 400]);
  });

  it('handles a zero span and negatives', () => {
    const flat = niceTicks(5, 5);
    expect(flat[0]).toBeLessThanOrEqual(5);
    expect(flat[flat.length - 1]).toBeGreaterThanOrEqual(5);
    expect(niceTicks(-10, 10, 4)).toEqual([-10, -5, 0, 5, 10]);
  });
});

describe('yDomain', () => {
  it('uses the explicit min and pads the max by 4%', () => {
    const d = yDomain(ACTIVATION, { min: 20 });
    expect(d.ticks).toEqual([20, 25, 30, 35]);
    expect([d.lo, d.hi]).toEqual([20, 35]);
  });

  it('starts at zero by default and drops below it for negative data', () => {
    expect(yDomain([3, 8]).lo).toBe(0);
    expect(yDomain([-6, 8]).lo).toBeLessThan(0);
  });

  it('survives empty input', () => {
    expect(yDomain([]).ticks.length).toBeGreaterThan(1);
  });
});

describe('thinLabels', () => {
  it('keeps every label when there is room', () => {
    expect(thinLabels(5, 700)).toEqual([0, 1, 2, 3, 4]);
  });

  it('anchors the first and the last label', () => {
    const picked = thinLabels(90, 400);
    expect(picked[0]).toBe(0);
    expect(picked[picked.length - 1]).toBe(89);
    expect(picked.length).toBeLessThanOrEqual(7);
  });

  it('never picks two labels closer than the step', () => {
    const picked = thinLabels(12, 300);
    for (let i = 1; i < picked.length; i++) {
      expect((picked[i] as number) - (picked[i - 1] as number)).toBeGreaterThanOrEqual(1);
    }
    expect(picked[0]).toBe(0);
  });
});

describe('nearestIndex', () => {
  it('snaps to the closest x', () => {
    expect(nearestIndex([0, 10, 20], 4)).toBe(0);
    expect(nearestIndex([0, 10, 20], 6)).toBe(1);
    expect(nearestIndex([0, 10, 20], 99)).toBe(2);
    expect(nearestIndex([], 1)).toBe(-1);
  });
});
