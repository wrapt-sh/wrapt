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
  invalidateAllBoards,
  invalidateBoardAux,
  invalidateBoardData,
  invalidateBoardLists,
  invalidateBoardsAfterRestore,
  invalidateBoardTemplates,
} from './invalidation';
import { frameTemplatesQuery, templatesQuery } from './requests';
import { shortcutsQuery } from './shortcuts/api';

const KEYS = {
  list: ['boards', 'list', 'boards', { filter: 'all' }],
  entity: ['boards', 'entity', 'B-1'],
  templates: ['boards', 'aux', 'templates'],
  frames: ['boards', 'aux', 'frame-templates'],
  shortcuts: ['boards', 'aux', 'shortcuts', 'me'],
  folders: ['boards', 'aux', 'folders'],
  members: ['boards', 'aux', 'members', 'B-1'],
  versions: ['boards', 'aux', 'versions', 'B-1'],
  version: ['boards', 'aux', 'version', 'B-1'],
  other: ['tasks', 'list', 'tasks', {}],
} as const;

const stale = (key: readonly unknown[]): boolean | undefined =>
  holder.qc.getQueryState(key)?.isInvalidated;

function sources(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return sources(path);
    return /\.tsx?$/.test(name) && !/\.(test|stories)\.tsx?$/.test(name) ? [path] : [];
  });
}

async function flush(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
}

beforeEach(() => {
  holder.qc = new QueryClient();
  for (const key of Object.values(KEYS)) holder.qc.setQueryData(key, { ok: true });
});

describe('Boards precise invalidation (PF-08)', () => {
  it('the open mark invalidates the lists only', async () => {
    await invalidateBoardLists();
    expect(stale(KEYS.list)).toBe(true);
    for (const key of [
      KEYS.entity,
      KEYS.templates,
      KEYS.frames,
      KEYS.shortcuts,
      KEYS.folders,
      KEYS.members,
      KEYS.other,
    ])
      expect(stale(key)).toBe(false);
  });

  it('a thumbnail or version write leaves the templates and shortcuts alone', async () => {
    invalidateBoardData();
    await flush();
    for (const key of [KEYS.list, KEYS.entity, KEYS.folders, KEYS.members])
      expect(stale(key)).toBe(true);
    for (const key of [KEYS.templates, KEYS.frames, KEYS.shortcuts, KEYS.other])
      expect(stale(key)).toBe(false);
  });

  it('a members write refreshes the other aux queries, not the static ones or the lists', async () => {
    invalidateBoardAux();
    await flush();
    expect(stale(KEYS.folders)).toBe(true);
    expect(stale(KEYS.members)).toBe(true);
    for (const key of [KEYS.list, KEYS.entity, KEYS.templates, KEYS.frames, KEYS.shortcuts])
      expect(stale(key)).toBe(false);
  });

  it('a write that can change a template board invalidates every Boards query', async () => {
    invalidateAllBoards();
    await flush();
    for (const key of Object.values(KEYS).filter((k) => k[0] === 'boards'))
      expect(stale(key)).toBe(true);
    expect(stale(KEYS.other)).toBe(false);
  });

  it('a template-affecting write refreshes the pickers only', async () => {
    invalidateBoardTemplates();
    await flush();
    for (const key of [KEYS.templates, KEYS.frames]) expect(stale(key)).toBe(true);
    for (const key of [
      KEYS.list,
      KEYS.entity,
      KEYS.shortcuts,
      KEYS.folders,
      KEYS.members,
      KEYS.versions,
      KEYS.version,
      KEYS.other,
    ])
      expect(stale(key)).toBe(false);
  });

  it('a restore refreshes boards, versions and templates, not members, folders or shortcuts', async () => {
    invalidateBoardsAfterRestore();
    await flush();
    for (const key of [
      KEYS.list,
      KEYS.entity,
      KEYS.versions,
      KEYS.version,
      KEYS.templates,
      KEYS.frames,
    ])
      expect(stale(key)).toBe(true);
    for (const key of [KEYS.shortcuts, KEYS.folders, KEYS.members, KEYS.other])
      expect(stale(key)).toBe(false);
  });

  it('no raw whole-module predicate remains outside invalidation.ts', () => {
    const offenders = sources(import.meta.dirname).filter(
      (p) =>
        !p.endsWith('invalidation.ts') &&
        /queryKey\[0\]\s*===\s*'boards'/.test(readFileSync(p, 'utf8')),
    );
    expect(offenders).toEqual([]);
  });

  it('the templates and the shortcuts are never stale by time', () => {
    expect(templatesQuery().staleTime).toBe(600_000);
    expect(frameTemplatesQuery().staleTime).toBe(600_000);
    expect(shortcutsQuery().staleTime).toBe(Infinity);
  });
});
