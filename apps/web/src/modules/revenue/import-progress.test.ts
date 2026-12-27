import { describe, expect, it } from 'vitest';
import { importLine, numbersReady } from './import-progress';
import type { RevenueStatus } from './types';

const part = (read: number, months_done: number, months: number) => ({ read, months_done, months });

describe('one line of an import', () => {
  it('says what was read and how much of the history that is', () => {
    expect(importLine(part(0, 0, 0), false).text).toBe('Starting');
    expect(importLine(part(0, 0, 12), true)).toEqual({ done: false, text: 'Waiting' });
    expect(importLine(part(1500, 11, 12), true).text).toBe('1,500 read, 91% of the history');
    expect(importLine(part(1500, 12, 12), true)).toEqual({ done: true, text: '1,500 read' });
  });
});

describe('whether the first numbers are there', () => {
  const status = (through: string | null, imported: (string | null)[]) =>
    ({
      current_build: through === null ? null : { data_through: through },
      sources: imported.map((last_backfill_at, i) => ({ id: String(i), last_backfill_at })),
    }) as unknown as RevenueStatus;

  it('needs a build that covers the end of every import', () => {
    expect(numbersReady(undefined)).toBe(false);
    expect(numbersReady(status('2026-10-20T10:00:00Z', []))).toBe(false);
    expect(numbersReady(status(null, ['2026-10-20T09:00:00Z']))).toBe(false);
    expect(numbersReady(status('2026-10-20T08:59:59Z', ['2026-10-20T09:00:00Z']))).toBe(false);
    expect(numbersReady(status('2026-10-20T09:00:00Z', ['2026-10-20T09:00:00Z']))).toBe(true);
    // A second account that is still being read: its project's numbers are not there yet.
    expect(numbersReady(status('2026-10-20T10:00:00Z', ['2026-10-20T09:00:00Z', null]))).toBe(
      false,
    );
  });
});
