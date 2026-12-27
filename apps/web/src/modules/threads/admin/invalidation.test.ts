import { readFileSync } from 'node:fs';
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
  invalidatePool,
  invalidatePoolAcceptance,
  invalidateRunnerPairings,
  invalidateRunnerServers,
  invalidateThreadCreated,
} from './invalidation';

const KEYS = {
  buckets: ['threads', 'aux', 'pool.buckets'],
  options: ['threads', 'aux', 'options'],
  summary: ['threads', 'aux', 'pool.summary'],
  acceptances: ['threads', 'aux', 'pool.acceptances'],
  list: ['threads', 'list', 'threads', { group: 'open' }],
  counts: ['threads', 'aux', 'counts'],
  countsProject: ['threads', 'aux', 'counts', 'P-1'],
  entity: ['threads', 'entity', 'TH-1'],
  history: ['threads', 'aux', 'chat.history', 'TH-1'],
  approvals: ['threads', 'aux', 'approvals', 'TH-1'],
  members: ['threads', 'aux', 'members', 'TH-1'],
  context: ['threads', 'aux', 'context', 'TH-1'],
  previews: ['threads', 'aux', 'previews', 'TH-1'],
  runners: ['threads', 'aux', 'admin-runners'],
  pairings: ['threads', 'aux', 'admin-runner-pairings'],
  secretNames: ['threads', 'aux', 'runner-secret-names', 'lab-docker'],
  serverOptions: ['threads', 'aux', 'admin-runner-server-options'],
  serverChoices: ['threads', 'aux', 'admin-runner-do-choices', 'c-1'],
  servers: ['threads', 'aux', 'admin-runner-servers'],
  server: ['threads', 'aux', 'admin-runner-server', 's-1'],
  serverCheck: ['threads', 'aux', 'admin-runner-server-destroy-check', 's-1'],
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

describe('Threads pool invalidation', () => {
  it('a pool write reaches the buckets and the summary only', async () => {
    await invalidatePool();
    expectOnly([KEYS.buckets, KEYS.summary, KEYS.options]);
  });

  it('the acceptance write also reaches the acceptances', async () => {
    await invalidatePoolAcceptance();
    expectOnly([KEYS.buckets, KEYS.summary, KEYS.options, KEYS.acceptances]);
  });

  it('a created thread reaches the lists, the counts and the pool, not per-thread data', async () => {
    await invalidateThreadCreated();
    expectOnly([
      KEYS.list,
      KEYS.counts,
      KEYS.countsProject,
      KEYS.summary,
      KEYS.buckets,
      KEYS.options,
    ]);
  });
});

describe('Threads pool dialogs source', () => {
  const read = (name: string): string => readFileSync(join(import.meta.dirname, name), 'utf8');

  it('no longer invalidates the whole threads module', () => {
    const source = read('PoolDialogs.tsx');
    expect(source).not.toMatch(/queryKey\[0\]\s*===\s*'threads'/);
    expect(source).not.toMatch(/queryClient\s*\.\s*invalidateQueries/);
  });

  it('the acceptance dialog uses the acceptance helper', () => {
    const source = read('PoolDialogs.tsx');
    const dialog = source.slice(source.indexOf('export function AcceptanceDialog'));
    expect(dialog.slice(0, dialog.indexOf('const submit'))).toContain('invalidatePoolAcceptance');
  });
});

describe('Threads runner pairing invalidation (OV4b)', () => {
  it('a pairing write reaches the runner list and the pairings only', async () => {
    await invalidateRunnerPairings();
    expectOnly([KEYS.runners, KEYS.pairings]);
  });
});

describe('Threads runner server invalidation (cloud runners)', () => {
  it('a server write or a runner change reaches the servers, the runners and the pairings, not the options or the choices', async () => {
    await invalidateRunnerServers();
    expectOnly([KEYS.runners, KEYS.pairings, KEYS.servers, KEYS.server, KEYS.serverCheck]);
  });

  it('the pairing write does not reach the servers', async () => {
    await invalidateRunnerPairings();
    expectOnly([KEYS.runners, KEYS.pairings]);
  });
});
