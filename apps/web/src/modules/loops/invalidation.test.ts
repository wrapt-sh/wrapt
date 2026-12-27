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
  invalidateLoopDefinitions,
  invalidateLoopRunCommand,
  invalidateLoopRunLive,
} from './invalidation';
import { accessQuery, versionQuery, versionsQuery } from './requests';

const KEYS = {
  list: ['loops', 'list', 'loops', {}],
  runsList: ['loops', 'list', 'loop_runs', { key: 'L-1' }],
  activity: ['loops', 'list', 'loop_runs', { scope: 'activity' }],
  entity: ['loops', 'entity', 'L-1'],
  otherEntity: ['loops', 'entity', 'L-2'],
  runEntity: ['loops', 'entity', 'L-1/run-3'],
  otherRunEntity: ['loops', 'entity', 'L-2/run-1'],
  versions: ['loops', 'aux', 'versions', 'L-1'],
  otherVersions: ['loops', 'aux', 'versions', 'L-2'],
  version: ['loops', 'aux', 'version', { key: 'L-1', version: 2 }],
  access: ['loops', 'aux', 'access', 'L-1'],
  runEvents: ['loops', 'aux', 'run-events', { key: 'L-1', run: 3 }],
  otherRunEvents: ['loops', 'aux', 'run-events', { key: 'L-2', run: 1 }],
  templates: ['loops', 'aux', 'templates'],
  pluginTools: ['loops', 'aux', 'plugin-tools'],
  schedule: ['loops', 'aux', 'schedule-preview', { cron: '* * * * *', timezone: 'UTC' }],
  titles: ['loops', 'aux', 'ref-titles', ['T-1']],
  proposals: ['shell', 'list', 'proposals', { loop: 'L-1', view: 'loop' }],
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

describe('Loops precise invalidation (ADR-0021 §5a)', () => {
  it('the seeded aux keys are the real key shapes', () => {
    expect(versionsQuery('L-1').queryKey).toEqual(KEYS.versions);
    expect(versionQuery('L-1', 2).queryKey).toEqual(KEYS.version);
    expect(accessQuery('L-1').queryKey).toEqual(KEYS.access);
  });

  it('a definition write of one loop refreshes the lists, that loop and the review lists', async () => {
    await invalidateLoopDefinitions('L-1');
    expectOnly([
      KEYS.list,
      KEYS.entity,
      KEYS.versions,
      KEYS.version,
      KEYS.access,
      KEYS.activity,
      KEYS.proposals,
    ]);
  });

  it('a definition write without a loop (create, freeze) refreshes every loop', async () => {
    await invalidateLoopDefinitions();
    expectOnly([
      KEYS.list,
      KEYS.entity,
      KEYS.otherEntity,
      KEYS.versions,
      KEYS.otherVersions,
      KEYS.version,
      KEYS.access,
      KEYS.activity,
      KEYS.proposals,
    ]);
  });

  it('a run command also refreshes that loop runs, run entities and run logs', async () => {
    await invalidateLoopRunCommand('L-1');
    expectOnly([
      KEYS.list,
      KEYS.entity,
      KEYS.versions,
      KEYS.version,
      KEYS.access,
      KEYS.proposals,
      KEYS.runsList,
      KEYS.activity,
      KEYS.runEntity,
      KEYS.runEvents,
    ]);
  });

  it('a live run event refreshes the lists, the entities and the review lists only', async () => {
    await invalidateLoopRunLive();
    expectOnly([
      KEYS.list,
      KEYS.entity,
      KEYS.otherEntity,
      KEYS.runEntity,
      KEYS.otherRunEntity,
      KEYS.proposals,
    ]);
  });
});

describe('Loops source scan', () => {
  it('the whole-module predicate is gone outside invalidation.ts', () => {
    const files: string[] = [];
    const walk = (dir: string): void => {
      for (const name of readdirSync(dir)) {
        const path = join(dir, name);
        if (statSync(path).isDirectory()) walk(path);
        else if (/\.tsx?$/.test(name) && !/\.test\.tsx?$/.test(name)) files.push(path);
      }
    };
    walk(import.meta.dirname);
    const offenders = files.filter(
      (f) =>
        !f.endsWith('invalidation.ts') &&
        /loopsFilter|scope\s*===\s*'loops'/.test(readFileSync(f, 'utf8')),
    );
    expect(offenders).toEqual([]);
  });
});
