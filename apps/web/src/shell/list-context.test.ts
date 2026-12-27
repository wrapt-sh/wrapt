import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  createListContextStore,
  listContextPosition,
  MAX_LIST_CONTEXTS,
  PEEK_CONTEXT_TTL_MS,
} from './list-context';

beforeEach(() => {
  sessionStorage.clear();
  vi.restoreAllMocks();
});

const list = (keys: string[], label = 'Pipeline') => ({ keys, layout: 'board' as const, label });

describe('the list context store', () => {
  it('reads back what it wrote, under its namespace', () => {
    const crm = createListContextStore('crm');
    const id = crm.write(list(['C-1', 'C-2']));
    expect(id).toBeTruthy();
    expect(crm.read(id ?? '')).toEqual(list(['C-1', 'C-2']));
    expect(sessionStorage.getItem(`wrapt.crm.context.${id ?? ''}`)).not.toBeNull();
  });

  it('keeps namespaces apart: another module never reads a snapshot', () => {
    const crm = createListContextStore('crm');
    const other = createListContextStore('other');
    const id = crm.write(list(['C-1']));
    expect(other.read(id ?? '')).toBeNull();
  });

  it('drops repeated keys so next never cycles', () => {
    const store = createListContextStore('crm');
    const id = store.write(list(['C-1', 'C-2', 'C-1', 'C-3']));
    expect(store.read(id ?? '')?.keys).toEqual(['C-1', 'C-2', 'C-3']);
  });

  it('reads no context for a missing id, an unknown id or corrupt data', () => {
    const store = createListContextStore('crm');
    expect(store.read(undefined)).toBeNull();
    expect(store.read('nope')).toBeNull();
    sessionStorage.setItem('wrapt.crm.context.bad', '{not json');
    expect(store.read('bad')).toBeNull();
    sessionStorage.setItem('wrapt.crm.context.odd', JSON.stringify({ keys: [1] }));
    expect(store.read('odd')).toBeNull();
  });

  it('keeps only the last snapshots', () => {
    const store = createListContextStore('crm');
    const ids = Array.from({ length: MAX_LIST_CONTEXTS + 2 }, (_, i) =>
      store.write(list([`C-${String(i)}`])),
    );
    expect(store.read(ids[0] ?? '')).toBeNull();
    expect(store.read(ids[1] ?? '')).toBeNull();
    expect(store.read(ids[2] ?? '')).not.toBeNull();
  });

  it('tolerates storage errors', () => {
    const store = createListContextStore('crm');
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('quota');
    });
    expect(store.write(list(['C-1']))).toBeNull();
  });

  it('hands a peeked list to the page of that key once, within the time limit', () => {
    const store = createListContextStore('crm');
    const id = store.write(list(['C-1', 'C-2'])) ?? '';
    store.rememberPeek('C-2', id);
    expect(store.takePeek('C-1')).toBeNull();
    expect(store.takePeek('C-2')).toBe(id);
    expect(store.takePeek('C-2')).toBeNull();
    store.rememberPeek('C-2', id, 1_000);
    expect(store.takePeek('C-2', 1_000 + PEEK_CONTEXT_TTL_MS + 1)).toBeNull();
    store.rememberPeek('C-9', id);
    expect(store.takePeek('C-9')).toBeNull();
  });
});

describe('listContextPosition', () => {
  const context = list(['C-1', 'C-2', 'C-3']);
  it('gives the position and neighbours, none past the ends', () => {
    expect(listContextPosition(context, 'C-2')).toEqual({
      position: 2,
      total: 3,
      prevKey: 'C-1',
      nextKey: 'C-3',
    });
    expect(listContextPosition(context, 'C-1')?.prevKey).toBeNull();
    expect(listContextPosition(context, 'C-3')?.nextKey).toBeNull();
  });
  it('is null when the key is not in the snapshot or there is no context', () => {
    expect(listContextPosition(context, 'C-9')).toBeNull();
    expect(listContextPosition(null, 'C-1')).toBeNull();
  });
});
