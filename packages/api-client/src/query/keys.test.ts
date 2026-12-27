import { describe, expect, it } from 'vitest';
import { auxKey, entityKey, listKey, parseQueryKey } from './keys.ts';

describe('query keys', () => {
  it('builds the convention keys', () => {
    expect(entityKey('tasks', 'T-205')).toEqual(['tasks', 'entity', 'T-205']);
    expect(listKey('tasks', 'tasks', { status: 'open' })).toEqual([
      'tasks',
      'list',
      'tasks',
      { status: 'open' },
    ]);
    expect(listKey('crm', 'deals')).toEqual(['crm', 'list', 'deals']);
    expect(auxKey('shell', 'links', 'M-41')).toEqual(['shell', 'aux', 'links', 'M-41']);
    expect(auxKey('shell', 'inbox')).toEqual(['shell', 'aux', 'inbox']);
  });

  it('round-trips through parseQueryKey', () => {
    expect(parseQueryKey(entityKey('tasks', 'T-205'))).toEqual({
      kind: 'entity',
      module: 'tasks',
      ref: 'T-205',
    });
    expect(parseQueryKey(listKey('crm', 'deals', { page: 1 }))).toEqual({
      kind: 'list',
      module: 'crm',
      collection: 'deals',
      params: { page: 1 },
    });
    expect(parseQueryKey(listKey('crm', 'deals'))).toEqual({
      kind: 'list',
      module: 'crm',
      collection: 'deals',
    });
    expect(parseQueryKey(auxKey('shell', 'links', 'M-41'))).toEqual({
      kind: 'aux',
      module: 'shell',
      name: 'links',
      params: 'M-41',
    });
  });

  it('rejects foreign keys', () => {
    expect(parseQueryKey(['analytics', 'q1', {}])).toBeUndefined();
    expect(parseQueryKey(['tasks'])).toBeUndefined();
    expect(parseQueryKey(['tasks', 'entity'])).toBeUndefined();
    expect(parseQueryKey(['tasks', 'entity', 5])).toBeUndefined();
    expect(parseQueryKey(['tasks', 'list', 7])).toBeUndefined();
    expect(parseQueryKey(['tasks', 'aux'])).toBeUndefined();
    expect(parseQueryKey([1, 'entity', 'T-1'])).toBeUndefined();
    expect(parseQueryKey([])).toBeUndefined();
  });
});
