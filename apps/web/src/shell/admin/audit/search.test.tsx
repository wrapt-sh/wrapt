import { describe, expect, it } from 'vitest';
import { adminSearchSchema } from '@/shell/routes/search-params';
import { attachmentFilename } from './api';
import { instantFromLocal, localDateTime } from './search';

describe('Audit search and dates', () => {
  it('accepts category arrays and comma links, discards invalid filters and retains System parameters', () => {
    expect(
      adminSearchSchema.parse({
        category: 'security,agent_call,security',
        range: 'bad',
        actor: 'bad',
        entry: 'bad',
        outcome: 'failed',
        tab: 'events',
        job_kind: 'search.backfill',
      }),
    ).toMatchObject({
      category: ['security', 'agent_call'],
      range: undefined,
      actor: undefined,
      entry: undefined,
      outcome: 'failed',
      tab: 'events',
      job_kind: 'search.backfill',
    });
    expect(adminSearchSchema.parse({ category: ['domain_write'] }).category).toEqual([
      'domain_write',
    ]);
  });
  it('round-trips a custom range in a zone with a fractional offset', () => {
    expect(instantFromLocal('2026-10-25T09:30', 'Asia/Kathmandu')).toBe('2026-10-25T03:45:00.000Z');
    expect(localDateTime('2026-10-25T03:45:00Z', 'Asia/Kathmandu')).toBe('2026-10-25T09:30');
  });
  it('rejects DST gaps and invalid dates, and uses the earlier instant for a repeated wall time', () => {
    expect(instantFromLocal('2026-03-29T02:30', 'Europe/Berlin')).toBeUndefined();
    expect(instantFromLocal('2026-02-30T12:00', 'Europe/Berlin')).toBeUndefined();
    expect(instantFromLocal('2026-10-25T02:30', 'Europe/Berlin')).toBe('2026-10-25T00:30:00.000Z');
  });
});

describe('Audit attachment filenames', () => {
  it('reads quoted, token and escaped names and prefers UTF-8 filename*', () => {
    expect(attachmentFilename('attachment; filename="audit.csv"')).toBe('audit.csv');
    expect(attachmentFilename('attachment; filename=audit.jsonl')).toBe('audit.jsonl');
    expect(attachmentFilename('attachment; filename="audit\\".csv"')).toBe('audit".csv');
    expect(
      attachmentFilename("attachment; filename=plain.csv; filename*=UTF-8''audit%20october.csv"),
    ).toBe('audit october.csv');
  });
  it('falls back from malformed UTF-8 and reports missing filenames', () => {
    expect(attachmentFilename("attachment; filename=plain.csv; filename*=UTF-8''%XX")).toBe(
      'plain.csv',
    );
    expect(attachmentFilename(null)).toBeUndefined();
  });
});
