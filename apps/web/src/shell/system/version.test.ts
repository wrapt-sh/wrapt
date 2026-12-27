import { describe, expect, it } from 'vitest';
import { compareRelease, isOutdated, parseRelease } from './version';

describe('parseRelease', () => {
  it('reads dated, numbered and build-suffixed releases', () => {
    expect(parseRelease('2026.10.23')).toEqual({ date: [2026, 10, 23], n: 0 });
    expect(parseRelease('2026.10.23.4')).toEqual({ date: [2026, 10, 23], n: 4 });
    expect(parseRelease('2026.10.23+abc123')).toEqual({ date: [2026, 10, 23], n: 0 });
    expect(parseRelease('2026.10.23.2+abc123')).toEqual({ date: [2026, 10, 23], n: 2 });
  });

  it.each([
    'dev',
    '',
    'a1b2c3d',
    '1f3a9c0d2e',
    '2026.10',
    '2026.13.01',
    '2026.10.32',
    'v2026.10.23',
  ])('does not parse %j', (value) => {
    expect(parseRelease(value)).toBeUndefined();
  });
});

describe('compareRelease', () => {
  it('orders by date, then by number; the build suffix does not count', () => {
    expect(compareRelease('2026.10.23', '2026.10.24')).toBeLessThan(0);
    expect(compareRelease('2026.11.01', '2026.10.24')).toBeGreaterThan(0);
    expect(compareRelease('2026.10.23.1', '2026.10.23.2')).toBeLessThan(0);
    expect(compareRelease('2026.10.23', '2026.10.23.0')).toBe(0);
    expect(compareRelease('2026.10.23+a', '2026.10.23+b')).toBe(0);
    expect(compareRelease('2026.10.23.10', '2026.10.23.9')).toBeGreaterThan(0);
  });

  it('is undefined when either side does not parse', () => {
    expect(compareRelease('dev', '2026.10.23')).toBeUndefined();
    expect(compareRelease('2026.10.23', 'a1b2c3d')).toBeUndefined();
  });
});

describe('isOutdated', () => {
  it('is true only when the client is older than the minimum', () => {
    expect(isOutdated('2026.10.22', '2026.10.23')).toBe(true);
    expect(isOutdated('2026.10.23.1', '2026.10.23.2')).toBe(true);
    expect(isOutdated('2026.10.23', '2026.10.23')).toBe(false);
    expect(isOutdated('2026.10.24', '2026.10.23')).toBe(false);
  });

  it('never blocks on a release or minimum that does not parse', () => {
    expect(isOutdated('dev', '2026.10.23')).toBe(false);
    expect(isOutdated('a1b2c3d', '2026.10.23')).toBe(false);
    expect(isOutdated('2026.10.22', 'dev')).toBe(false);
    expect(isOutdated('2026.10.22', undefined)).toBe(false);
  });
});
