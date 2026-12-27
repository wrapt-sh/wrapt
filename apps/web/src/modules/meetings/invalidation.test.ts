import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { QueryClient } from '@tanstack/react-query';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const holder = vi.hoisted(() => ({ qc: undefined as unknown as QueryClient }));
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  invalidateQueries: (filters: Parameters<QueryClient['invalidateQueries']>[0]) =>
    holder.qc.invalidateQueries(filters),
}));

import {
  invalidateMeetingActionItems,
  invalidateMeetingSeries,
  invalidateMeetingWrite,
} from './invalidation';
import { meetingLinksQuery, transcriptQuery } from './requests';

const KEYS = {
  list: ['meetings', 'list', 'meetings', { filters: {} }],
  actionItems: ['meetings', 'list', 'action_items', { filters: {} }],
  entity: ['meetings', 'entity', 'M-1'],
  otherEntity: ['meetings', 'entity', 'M-2'],
  links: ['meetings', 'aux', 'links', { key: 'M-1' }],
  otherLinks: ['meetings', 'aux', 'links', { key: 'M-2' }],
  transcript: ['meetings', 'aux', 'transcript', { key: 'M-1' }],
  otherTranscript: ['meetings', 'aux', 'transcript', { key: 'M-2' }],
  seriesList: ['meetings', 'aux', 'series-list'],
  series: ['meetings', 'aux', 'series', { id: 'S-1' }],
  search: ['meetings', 'aux', 'search', { q: 'x' }],
  companies: ['meetings', 'aux', 'companies', { q: 'x' }],
  recorder: ['meetings', 'aux', 'recorder'],
  other: ['tasks', 'list', 'tasks', {}],
} as const;

const stale = (key: readonly unknown[]): boolean | undefined =>
  holder.qc.getQueryState(key)?.isInvalidated;

function expectOnly(reached: readonly (readonly unknown[])[]): void {
  for (const key of Object.values(KEYS)) expect(stale(key)).toBe(reached.includes(key));
}

beforeEach(() => {
  holder.qc = new QueryClient();
  for (const key of Object.values(KEYS)) holder.qc.setQueryData(key, { ok: true });
});

describe('Meetings precise invalidation (ADR-0021 §5a)', () => {
  it('the seeded keys are the real key shapes', () => {
    expect(transcriptQuery('M-1').queryKey).toEqual(KEYS.transcript);
    expect(meetingLinksQuery('M-1').queryKey).toEqual(KEYS.links);
  });

  it('a field write refreshes the meeting, the lists, its links and transcript', async () => {
    await invalidateMeetingWrite('M-1', { visibility: false });
    expectOnly([
      KEYS.list,
      KEYS.actionItems,
      KEYS.entity,
      KEYS.links,
      KEYS.transcript,
      KEYS.search,
      KEYS.companies,
    ]);
  });

  it('a delete or visibility change also refreshes the series', async () => {
    await invalidateMeetingWrite('M-1', { visibility: true });
    expectOnly([
      KEYS.list,
      KEYS.actionItems,
      KEYS.entity,
      KEYS.links,
      KEYS.transcript,
      KEYS.search,
      KEYS.companies,
      KEYS.seriesList,
      KEYS.series,
    ]);
  });

  it('a deleted meeting no longer stays in a cached search', async () => {
    holder.qc.setQueryData(KEYS.search, { items: [{ key: 'M-1' }] });
    await invalidateMeetingWrite('M-1', { visibility: true });
    expect(stale(KEYS.search)).toBe(true);
    expect(stale(KEYS.companies)).toBe(true);
  });

  it('a series write refreshes the series and the meetings list only', async () => {
    await invalidateMeetingSeries();
    expectOnly([KEYS.seriesList, KEYS.series, KEYS.list]);
  });

  it('a decided suggestion refreshes the action items, the meetings and the lists', async () => {
    await invalidateMeetingActionItems();
    expectOnly([KEYS.actionItems, KEYS.list, KEYS.entity, KEYS.otherEntity]);
  });
});

describe('Meetings source scan', () => {
  it('no call site matches the whole module outside invalidation.ts', () => {
    const root = import.meta.dirname;
    const files: string[] = [];
    const walk = (dir: string): void => {
      for (const name of readdirSync(dir)) {
        const path = join(dir, name);
        if (statSync(path).isDirectory()) walk(path);
        else if (/\.tsx?$/.test(name) && !/\.test\.tsx?$/.test(name)) files.push(path);
      }
    };
    walk(root);
    const offenders = files.filter(
      (f) =>
        !f.endsWith('invalidation.ts') &&
        /queryKey\[0\]\s*===\s*'meetings'/.test(readFileSync(f, 'utf8')),
    );
    expect(offenders).toEqual([]);
  });
});
