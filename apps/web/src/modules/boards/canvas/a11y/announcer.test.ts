import { addItem, deleteItems, setGeometry } from '@wrapt/board-engine';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as Y from 'yjs';
import { itemId, makeBoardStore, TEST_USER } from '../test-support';
import { COALESCE_MS, describeChanges, RemoteChangeAnnouncer, type ItemChange } from './announcer';

/** A second replica of the document, whose edits reach the store as updates of other people. */
function replica(doc: Y.Doc) {
  const other = new Y.Doc();
  Y.applyUpdate(other, Y.encodeStateAsUpdate(doc));
  return {
    doc: other,
    send(target: Y.Doc) {
      Y.applyUpdate(target, Y.encodeStateAsUpdate(other, Y.encodeStateVector(target)));
    },
  };
}

const spec = (n: number, t: 'sticky' | 'frame' = 'sticky', by = 'person-7') => ({
  id: itemId(n),
  t,
  g: [0, 0, 100, 100, 0, null] as [number, number, number, number, number, null],
  z: `b${String(n)}`,
  by,
  ts: 1,
});

describe('remote change announcements (BD7c1 C3)', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  function setup(personName?: (id: string) => string | undefined) {
    const store = makeBoardStore([
      { n: 1, x: 0, y: 0 },
      { n: 2, x: 200, y: 0 },
      { n: 3, x: 400, y: 0 },
      { n: 4, t: 'frame', x: 0, y: 300 },
    ]);
    const emit = vi.fn<(message: string) => void>();
    const announcer = new RemoteChangeAnnouncer(store, {
      emit,
      ...(personName ? { personName } : {}),
    });
    announcer.start();
    return { store, emit, announcer, remote: replica(store.doc) };
  }

  it('says that three items moved, anonymously', () => {
    const { store, emit, remote } = setup();
    for (const n of [1, 2, 3]) setGeometry(remote.doc, itemId(n), [50, 50, 100, 100, 0, null]);
    remote.send(store.doc);
    expect(emit).not.toHaveBeenCalled();
    vi.advanceTimersByTime(COALESCE_MS);
    expect(emit).toHaveBeenCalledExactlyOnceWith('3 items moved');
  });

  it('says that a frame was deleted', () => {
    const { store, emit, remote } = setup();
    deleteItems(remote.doc, [itemId(4)], { frameChildren: 'keep' });
    remote.send(store.doc);
    vi.advanceTimersByTime(COALESCE_MS);
    expect(emit).toHaveBeenCalledExactlyOnceWith('A frame was deleted');
  });

  it('names the creator on a creation only', () => {
    const { store, emit, remote } = setup((id) => (id === 'person-7' ? 'Tom Weber' : undefined));
    addItem(remote.doc, spec(10));
    remote.send(store.doc);
    vi.advanceTimersByTime(COALESCE_MS);
    expect(emit).toHaveBeenLastCalledWith('A sticky note was added by Tom Weber');
    setGeometry(remote.doc, itemId(1), [9, 9, 100, 100, 0, null]);
    remote.send(store.doc);
    vi.advanceTimersByTime(COALESCE_MS);
    expect(emit).toHaveBeenLastCalledWith('A sticky note was moved');
  });

  it('does not show a creator it cannot name, or a raw id', () => {
    const { store, emit, remote } = setup();
    addItem(remote.doc, spec(10, 'sticky', 'user:0198f0c0-aaaa'));
    remote.send(store.doc);
    vi.advanceTimersByTime(COALESCE_MS);
    expect(emit).toHaveBeenCalledExactlyOnceWith('A sticky note was added');
  });

  it('coalesces transactions of one window into one message', () => {
    const { store, emit, remote } = setup();
    setGeometry(remote.doc, itemId(1), [1, 1, 100, 100, 0, null]);
    remote.send(store.doc);
    vi.advanceTimersByTime(400);
    setGeometry(remote.doc, itemId(2), [1, 1, 100, 100, 0, null]);
    remote.send(store.doc);
    vi.advanceTimersByTime(400);
    addItem(remote.doc, spec(11));
    remote.send(store.doc);
    expect(emit).not.toHaveBeenCalled();
    vi.advanceTimersByTime(COALESCE_MS);
    expect(emit).toHaveBeenCalledExactlyOnceWith('A sticky note was added. 2 items moved');
  });

  it('says nothing for an item added and deleted in the same window', () => {
    const { store, emit, remote } = setup();
    addItem(remote.doc, spec(12));
    remote.send(store.doc);
    deleteItems(remote.doc, [itemId(12)], { frameChildren: 'keep' });
    remote.send(store.doc);
    vi.advanceTimersByTime(COALESCE_MS * 2);
    expect(emit).not.toHaveBeenCalled();
  });

  it('does not announce the own edits of this tab as remote, undo included', () => {
    const { store, emit } = setup();
    store.transact(() => {
      setGeometry(store.doc, itemId(1), [70, 70, 100, 100, 0, null]);
    });
    store.gestureEnd();
    store.undo();
    addItem(store.doc, { ...spec(13), by: TEST_USER });
    vi.advanceTimersByTime(COALESCE_MS * 2);
    expect(emit).not.toHaveBeenCalled();
  });

  it('stops listening when stopped', () => {
    const { store, emit, announcer, remote } = setup();
    announcer.stop();
    setGeometry(remote.doc, itemId(1), [5, 5, 100, 100, 0, null]);
    remote.send(store.doc);
    vi.advanceTimersByTime(COALESCE_MS * 2);
    expect(emit).not.toHaveBeenCalled();
  });

  it('describes counts and kinds', () => {
    const change = (kind: ItemChange['kind'], item = 'Sticky note'): ItemChange => ({
      kind,
      item,
      by: 'x',
    });
    expect(describeChanges(new Map())).toBe('');
    expect(describeChanges(new Map([['a', change('added', 'Image')]]))).toBe('An image was added');
    expect(
      describeChanges(
        new Map([
          ['a', change('deleted')],
          ['b', change('deleted', 'Frame')],
        ]),
      ),
    ).toBe('2 items were deleted');
    expect(describeChanges(new Map([['a', change('changed')]]))).toBe('A sticky note was changed');
  });

  it('announces one remote move on a 500-item board without reading the whole board', () => {
    const store = makeBoardStore(
      Array.from({ length: 500 }, (_, index) => ({ n: index + 1, x: index * 10, y: 0 })),
    );
    const emit = vi.fn<(message: string) => void>();
    const announcer = new RemoteChangeAnnouncer(store, { emit });
    announcer.start();
    const items = vi.spyOn(store, 'items');
    const remote = replica(store.doc);
    setGeometry(remote.doc, itemId(250), [5, 5, 100, 100, 0, null]);
    remote.send(store.doc);
    vi.advanceTimersByTime(COALESCE_MS);
    expect(emit).toHaveBeenCalledExactlyOnceWith('A sticky note was moved');
    expect(items).not.toHaveBeenCalled();
  });

  it('keeps a local edit and its undo silent', () => {
    const { store, emit } = setup();
    store.transact(() => {
      setGeometry(store.doc, itemId(2), [80, 80, 100, 100, 0, null]);
    });
    store.gestureEnd();
    store.undo();
    vi.advanceTimersByTime(COALESCE_MS * 2);
    expect(emit).not.toHaveBeenCalled();
  });
});
