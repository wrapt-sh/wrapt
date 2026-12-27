import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  MAX_TASK_CONTEXTS,
  PEEK_CONTEXT_TTL_MS,
  readTaskContext,
  rememberPeekContext,
  takePeekContext,
  taskContextPosition,
  writeTaskContext,
} from './task-context';

beforeEach(() => {
  sessionStorage.clear();
  vi.restoreAllMocks();
});

const list = (keys: string[], label = 'All open') => ({ keys, layout: 'list' as const, label });

describe('task context storage', () => {
  it('reads back what it wrote', () => {
    const id = writeTaskContext(list(['T-1', 'T-2']));
    expect(id).toBeTruthy();
    expect(readTaskContext(id ?? '')).toEqual(list(['T-1', 'T-2']));
  });
  it('drops repeated keys (a list grouped by multi-label) so next never cycles', () => {
    const id = writeTaskContext(list(['T-1', 'T-2', 'T-1', 'T-3']));
    const context = readTaskContext(id ?? '');
    expect(context?.keys).toEqual(['T-1', 'T-2', 'T-3']);
    expect(taskContextPosition(context, 'T-2')).toEqual({
      position: 2,
      total: 3,
      prevKey: 'T-1',
      nextKey: 'T-3',
    });
    sessionStorage.setItem(
      'wrapt.tasks.context.dup',
      JSON.stringify(list(['T-1', 'T-2', 'T-1', 'T-3'])),
    );
    expect(readTaskContext('dup')?.keys).toEqual(['T-1', 'T-2', 'T-3']);
  });
  it('keeps two overlapping snapshots independent', () => {
    const a = writeTaskContext(list(['T-1', 'T-2']));
    const b = writeTaskContext({ keys: ['T-9'], layout: 'board', label: 'Board' });
    expect(a).not.toBe(b);
    expect(readTaskContext(a ?? '')?.keys).toEqual(['T-1', 'T-2']);
    expect(readTaskContext(b ?? '')?.layout).toBe('board');
  });
  it('reads no context for a missing id, an unknown id or corrupt data', () => {
    expect(readTaskContext(undefined)).toBeNull();
    expect(readTaskContext('nope')).toBeNull();
    sessionStorage.setItem('wrapt.tasks.context.bad', '{not json');
    expect(readTaskContext('bad')).toBeNull();
    sessionStorage.setItem('wrapt.tasks.context.odd', JSON.stringify({ keys: [1] }));
    expect(readTaskContext('odd')).toBeNull();
  });
  it('survives a corrupt index', () => {
    sessionStorage.setItem('wrapt.tasks.context.index', '{oops');
    const id = writeTaskContext(list(['T-1']));
    expect(readTaskContext(id ?? '')?.keys).toEqual(['T-1']);
  });
  it('keeps only the last snapshots', () => {
    const ids = Array.from({ length: MAX_TASK_CONTEXTS + 3 }, (_, i) =>
      writeTaskContext(list([`T-${String(i)}`])),
    );
    expect(readTaskContext(ids[0] ?? '')).toBeNull();
    expect(readTaskContext(ids[2] ?? '')).toBeNull();
    expect(readTaskContext(ids[3] ?? '')).not.toBeNull();
    expect(readTaskContext(ids.at(-1) ?? '')).not.toBeNull();
  });
  it('tolerates storage errors', () => {
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('quota');
    });
    expect(writeTaskContext(list(['T-1']))).toBeNull();
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    expect(readTaskContext('x')).toBeNull();
  });
});

describe('taskContextPosition', () => {
  const context = list(['T-1', 'T-2', 'T-3']);
  it('gives the position and neighbours', () => {
    expect(taskContextPosition(context, 'T-2')).toEqual({
      position: 2,
      total: 3,
      prevKey: 'T-1',
      nextKey: 'T-3',
    });
  });
  it('has no neighbour past the ends', () => {
    expect(taskContextPosition(context, 'T-1')?.prevKey).toBeNull();
    expect(taskContextPosition(context, 'T-3')?.nextKey).toBeNull();
  });
  it('is null when the key is not in the snapshot or there is no context', () => {
    expect(taskContextPosition(context, 'T-9')).toBeNull();
    expect(taskContextPosition(null, 'T-1')).toBeNull();
  });
});

describe('peek context hand-off', () => {
  it('hands the peeked list to the page of that task once', () => {
    const id = writeTaskContext(list(['T-1', 'T-2'])) ?? '';
    rememberPeekContext('T-2', id);
    expect(takePeekContext('T-1')).toBeNull(); // another task never claims it
    expect(takePeekContext('T-2')).toBe(id);
    expect(takePeekContext('T-2')).toBeNull(); // claimed: a later visit starts without a list
  });
  it('drops a stale hand-off and one whose list lost the task', () => {
    const id = writeTaskContext(list(['T-1', 'T-2'])) ?? '';
    rememberPeekContext('T-2', id, 1_000);
    expect(takePeekContext('T-2', 1_000 + PEEK_CONTEXT_TTL_MS + 1)).toBeNull();
    rememberPeekContext('T-9', id);
    expect(takePeekContext('T-9')).toBeNull();
  });
});
