import { QueryClient } from '@tanstack/react-query';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const holder = vi.hoisted(() => ({ qc: undefined as unknown as QueryClient }));
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  invalidateQueries: (filters: Parameters<QueryClient['invalidateQueries']>[0]) =>
    holder.qc.invalidateQueries(filters),
}));

import { backlinksQuery } from './backlinks';
import { invalidateNotes } from './invalidation';
import {
  editsQuery,
  noteQuery,
  recentQuery,
  sharedQuery,
  sharesQuery,
  spacesQuery,
  trashQuery,
  treeQuery,
} from './requests';

const KEYS = {
  spaces: spacesQuery().queryKey,
  tree: treeQuery('S-1').queryKey,
  recent: recentQuery().queryKey,
  trash: trashQuery().queryKey,
  shared: sharedQuery().queryKey,
  entityA: noteQuery('N-1').queryKey,
  entityB: noteQuery('N-2').queryKey,
  editsA: editsQuery('N-1').queryKey,
  editsB: editsQuery('N-2').queryKey,
  sharesA: sharesQuery('N-1').queryKey,
  sharesB: sharesQuery('N-2').queryKey,
  linksA: backlinksQuery('N-1').queryKey,
  linksB: backlinksQuery('N-2').queryKey,
  linksTarget: ['shell', 'aux', 'links', 'T-1'],
  linksOther: ['shell', 'aux', 'links', 'T-9'],
  proposals: ['shell', 'list', 'proposals', { target: 'N-1' }],
  proposal: ['shell', 'aux', 'proposal', 'PC-1'],
  task: ['tasks', 'entity', 'T-1'],
  tasks: ['tasks', 'list', 'tasks', {}],
} as const;

const stale = (key: readonly unknown[]): boolean | undefined =>
  holder.qc.getQueryState(key)?.isInvalidated;

beforeEach(() => {
  holder.qc = new QueryClient();
  for (const key of Object.values(KEYS)) holder.qc.setQueryData(key, { ok: true });
});

describe('Notes precise invalidation', () => {
  it('without refs: lists, every entity, edits and shares query; no links, proposals or other modules', async () => {
    await invalidateNotes();
    for (const key of [
      KEYS.spaces,
      KEYS.tree,
      KEYS.recent,
      KEYS.trash,
      KEYS.shared,
      KEYS.entityA,
      KEYS.entityB,
      KEYS.editsA,
      KEYS.editsB,
      KEYS.sharesA,
      KEYS.sharesB,
    ])
      expect(stale(key)).toBe(true);
    for (const key of [
      KEYS.linksA,
      KEYS.linksB,
      KEYS.linksTarget,
      KEYS.proposals,
      KEYS.proposal,
      KEYS.task,
      KEYS.tasks,
    ])
      expect(stale(key)).toBe(false);
  });

  it('with refs: the lists, those entities, edits and shell links of the endpoints only', async () => {
    await invalidateNotes(['N-1', 'T-1']);
    for (const key of [
      KEYS.spaces,
      KEYS.tree,
      KEYS.recent,
      KEYS.trash,
      KEYS.shared,
      KEYS.entityA,
      KEYS.editsA,
      KEYS.sharesA,
      KEYS.linksA,
      KEYS.linksTarget,
    ])
      expect(stale(key)).toBe(true);
    for (const key of [
      KEYS.entityB,
      KEYS.editsB,
      KEYS.sharesB,
      KEYS.linksB,
      KEYS.linksOther,
      KEYS.proposals,
      KEYS.proposal,
      KEYS.task,
      KEYS.tasks,
    ])
      expect(stale(key)).toBe(false);
  });
});
