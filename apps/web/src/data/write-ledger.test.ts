import { QueryClient } from '@tanstack/react-query';
import { describe, expect, it } from 'vitest';
import { createGeneration, createWriteLedger } from './write-ledger';

const full = {
  key: 'T-1',
  version: 1,
  description_md: 'Server text',
  custom: { kind: 'feature', surface: 'web', nested: { keep: true, remove: 1 } },
  labels: ['first', 'second'],
};
const setup = () => {
  const generation = createGeneration();
  const ledger = createWriteLedger(new QueryClient(), { generation });
  ledger.applyServer('T-1', full, 0);
  return { ledger, generation };
};

describe('partial snapshots (WK1 A2, D4)', () => {
  it('merges same-version and newer partial rows, then replaces with a full snapshot', () => {
    const { ledger } = setup();
    ledger.applyServerMany(
      [{ ref: 'T-1', snapshot: { key: 'T-1', version: 1, title: 'Row' } }],
      0,
      undefined,
      true,
    );
    expect(ledger.derive('T-1')).toMatchObject({ description_md: 'Server text', title: 'Row' });
    ledger.applyServerMany(
      [{ ref: 'T-1', snapshot: { key: 'T-1', version: 2, title: 'New' } }],
      0,
      undefined,
      true,
    );
    expect(ledger.derive('T-1')).toMatchObject({
      description_md: 'Server text',
      title: 'New',
      version: 2,
    });
    ledger.applyServer('T-1', { key: 'T-1', version: 2, title: 'Full' }, 0);
    expect(ledger.derive('T-1')).toEqual({ key: 'T-1', version: 2, title: 'Full' });
  });

  it('never merges partial rows with data from before a quarantine or an older generation', () => {
    const { ledger, generation } = setup();
    generation.advance();
    ledger.purge(['T-1']);
    ledger.applyServerMany(
      [{ ref: 'T-1', snapshot: { key: 'T-1', version: 2 } }],
      0,
      undefined,
      true,
    );
    expect(ledger.derive('T-1')).toBeUndefined();
    ledger.applyServerMany(
      [{ ref: 'T-1', snapshot: { key: 'T-1', version: 1 } }],
      1,
      undefined,
      true,
    );
    expect(ledger.derive('T-1')).toEqual({ key: 'T-1', version: 1 });
    const t = setup();
    t.generation.advance();
    t.ledger.applyServerMany(
      [{ ref: 'T-1', snapshot: { key: 'T-1', version: 1 } }],
      1,
      undefined,
      true,
    );
    expect(t.ledger.derive('T-1')).toEqual({ key: 'T-1', version: 1 });
  });
});

describe('RFC 7386 overlays (WK1 A2, D5)', () => {
  it('recursively merges objects, deletes null members and replaces arrays and scalars', () => {
    const { ledger } = setup();
    ledger.addPending(
      'T-1',
      { custom: { kind: 'bug', nested: { remove: null, add: 2 } }, labels: ['only'] },
      'a',
    );
    expect(ledger.derive('T-1')).toMatchObject({
      custom: { kind: 'bug', surface: 'web', nested: { keep: true, add: 2 } },
      labels: ['only'],
    });
    expect((ledger.derive('T-1')?.custom as Record<string, unknown>).nested).toEqual({
      keep: true,
      add: 2,
    });
    expect(full.custom.nested).toEqual({ keep: true, remove: 1 });
    ledger.addPending('T-1', { custom: { nested: 'scalar' }, description_md: null }, 'b');
    expect(ledger.derive('T-1')).not.toHaveProperty('description_md');
    expect(ledger.derive('T-1')?.custom).toMatchObject({ nested: 'scalar' });
  });

  it('rolls back the first custom edit while preserving the second and restoring server values', () => {
    const { ledger } = setup();
    const a = ledger.addPending('T-1', { custom: { kind: 'bug' } }, 'a');
    ledger.addPending('T-1', { custom: { surface: 'api' } }, 'b');
    expect(ledger.derive('T-1')?.custom).toMatchObject({ kind: 'bug', surface: 'api' });
    ledger.settle('T-1', a);
    expect(ledger.derive('T-1')?.custom).toMatchObject({ kind: 'feature', surface: 'api' });
  });

  it('merges an object patch over a scalar or array as an empty object', () => {
    const { ledger } = setup();
    ledger.addPending(
      'T-1',
      { labels: { item: 'one', absent: null }, title: { text: 'New' } },
      'a',
    );
    expect(ledger.derive('T-1')).toMatchObject({ labels: { item: 'one' }, title: { text: 'New' } });
  });
});

describe('flush over cached entities', () => {
  it('updates every copy that has a version and leaves another view of the same ref alone', () => {
    const client = new QueryClient();
    const ledger = createWriteLedger(client, { generation: createGeneration() });
    // The CRM's person and the shell's view of the same contact share the ref, not the shape.
    const view = { ref: 'P-214', name: 'Maya Okafor', identifiers: [] };
    client.setQueryData(['crm', 'entity', 'P-214'], { key: 'P-214', version: 1 });
    client.setQueryData(['shell', 'entity', 'P-214'], view);
    ledger.applyServer('P-214', { key: 'P-214', version: 2, full_name: 'Maya Okafor' }, 0);
    expect(client.getQueryData(['crm', 'entity', 'P-214'])).toMatchObject({ version: 2 });
    expect(client.getQueryData(['shell', 'entity', 'P-214'])).toBe(view);
  });
});

describe('flush over cached lists', () => {
  it('updates every changed row of a list and leaves an unrelated list untouched', () => {
    const queryClient = new QueryClient();
    const ledger = createWriteLedger(queryClient, { generation: createGeneration() });
    const row = (n: number, version: number) => ({
      key: `T-${String(n)}`,
      version,
      title: `v${String(version)}`,
    });
    const listA = { items: [row(1, 1), row(2, 1), row(3, 1), row(4, 1)] };
    const listB = { items: [row(9, 1)] };
    queryClient.setQueryData(['tasks', 'list', 'a'], listA);
    queryClient.setQueryData(['tasks', 'list', 'b'], listB);
    ledger.applyServerMany(
      [
        { ref: 'T-1', snapshot: row(1, 1) },
        { ref: 'T-2', snapshot: row(2, 1) },
        { ref: 'T-3', snapshot: row(3, 1) },
        { ref: 'T-4', snapshot: row(4, 1) },
        { ref: 'T-9', snapshot: row(9, 1) },
      ],
      0,
    );
    ledger.applyServerMany(
      [
        { ref: 'T-1', snapshot: row(1, 2) },
        { ref: 'T-3', snapshot: row(3, 2) },
        { ref: 'T-4', snapshot: row(4, 2) },
      ],
      0,
    );
    const next = queryClient.getQueryData<{ items: ReturnType<typeof row>[] }>([
      'tasks',
      'list',
      'a',
    ]);
    expect(next?.items.map((r) => r.version)).toEqual([2, 1, 2, 2]);
    expect(queryClient.getQueryData(['tasks', 'list', 'b'])).toBe(listB);
  });
});
