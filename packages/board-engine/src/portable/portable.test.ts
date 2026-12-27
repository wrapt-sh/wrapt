import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { createBoardDoc, getItems } from '../model/doc.ts';
import { isValidItemId } from '../model/ids.ts';
import { addItem, readAllItems, readItem } from '../model/items.ts';
import { compareKeys } from '../model/rank.ts';
import { getRichText } from '../model/text.ts';
import type { BoardItem } from '../model/types.ts';
import { createRng, makeItem } from '../testing/index.ts';
import { resolveConnectorItem } from '../router/connector.ts';
import { indexById } from '../model/items.ts';
import { fromPortable } from './from-portable.ts';
import { fragmentToMarkdown, setFragmentFromMarkdown } from './markdown.ts';
import { toPortable } from './to-portable.ts';
import { PortableError, validatePortableBoard } from './types.ts';
import type { PortableBoard, PortableItem } from './types.ts';
import * as Y from 'yjs';

const FIXTURES = [
  'all-item-types',
  'frame-with-children',
  'connectors',
  'rich-text',
  'presentation',
] as const;

function fixture(name: string): PortableBoard {
  const url = new URL(`../../fixtures/portable/${name}.json`, import.meta.url);
  return JSON.parse(readFileSync(url, 'utf8')) as PortableBoard;
}

const NOW = 1_800_000_000_000;
const ACTOR = 'user:00000000-0000-7000-8000-0000000000aa';

function paste(doc: Y.Doc, json: unknown, extra: Partial<Parameters<typeof fromPortable>[2]> = {}) {
  return fromPortable(doc, json, {
    mode: 'paste',
    now: NOW,
    by: ACTOR,
    rng: createRng(7),
    ...extra,
  });
}

function item(board: PortableBoard, id: string): PortableItem {
  const found = board.items.find((candidate) => candidate.id === id);
  if (!found) throw new Error(`missing ${id}`);
  return found;
}

function rec(value: unknown): Record<string, unknown> {
  return value as Record<string, unknown>;
}

function expectCode(run: () => unknown, code: string): PortableError {
  try {
    run();
  } catch (error) {
    expect(error).toBeInstanceOf(PortableError);
    expect((error as PortableError).code).toBe(code);
    return error as PortableError;
  }
  throw new Error(`expected PortableError ${code}`);
}

describe('fixtures', () => {
  it.each(FIXTURES)('%s is valid and survives a board copy unchanged', (name) => {
    const json = fixture(name);
    expect(validatePortableBoard(json)).toEqual({ ok: true, errors: [] });
    const doc = createBoardDoc();
    const result = fromPortable(doc, json, { mode: 'copy', now: NOW, by: ACTOR });
    expect(result.ids).toEqual(json.items.map((entry) => entry.id));
    expect(toPortable(doc, { mode: 'export' })).toEqual(json);
  });

  it('covers every item type', () => {
    const types = new Set(fixture('all-item-types').items.map((entry) => entry.t));
    expect(types.size).toBe(12);
  });
});

describe('toPortable', () => {
  it('writes the flat form in (z, id) order and leaves out by, ts and up', () => {
    const doc = createBoardDoc();
    fromPortable(doc, fixture('frame-with-children'), { mode: 'copy', now: NOW, by: ACTOR });
    const board = toPortable(doc, { mode: 'export' });
    expect(board.format).toBe('harness-board');
    expect(board.version).toBe(1);
    const child = item(board, 'chdBBBBBBBB2');
    expect(child).toMatchObject({ x: 220, y: 40, w: 160, h: 160, r: 5, p: 'frmBBBBBBBB1' });
    expect(child).not.toHaveProperty('by');
    expect(child).not.toHaveProperty('ts');
    expect(child).not.toHaveProperty('up');
    expect(item(board, 'outBBBBBBBB1')).not.toHaveProperty('p');
    expect(item(board, 'frmBBBBBBBB1').pr).toBe('a0');
    expect(board.items.map((entry) => entry.z)).toEqual(['a0', 'a1', 'a2', 'a3', 'a4']);
  });

  it('writes a child selected without its frame in world coordinates with no p', () => {
    const doc = createBoardDoc();
    fromPortable(doc, fixture('frame-with-children'), { mode: 'copy', now: NOW, by: ACTOR });
    const board = toPortable(doc, { mode: 'paste-source', ids: ['chdBBBBBBBB2'] });
    expect(board.items).toHaveLength(1);
    expect(board.items[0]).toMatchObject({ x: 320, y: 140 });
    expect(board.items[0]).not.toHaveProperty('p');
  });

  it('brings the children of a selected frame in paste-source mode only', () => {
    const doc = createBoardDoc();
    fromPortable(doc, fixture('frame-with-children'), { mode: 'copy', now: NOW, by: ACTOR });
    const withChildren = toPortable(doc, { mode: 'paste-source', ids: ['frmBBBBBBBB1'] });
    expect(withChildren.items.map((entry) => entry.id).sort()).toEqual([
      'chdBBBBBBBB1',
      'chdBBBBBBBB2',
      'frmBBBBBBBB1',
    ]);
    const exact = toPortable(doc, { mode: 'export', ids: ['frmBBBBBBBB1'] });
    expect(exact.items.map((entry) => entry.id)).toEqual(['frmBBBBBBBB1']);
  });

  it('turns a connector end attached to an excluded item into a free end at its point', () => {
    const doc = createBoardDoc();
    fromPortable(doc, fixture('connectors'), { mode: 'copy', now: NOW, by: ACTOR });
    const board = toPortable(doc, {
      mode: 'paste-source',
      ids: ['aaaCCCCCCCC1', 'c1CCCCCCCCC1'],
    });
    const c = rec(item(board, 'c1CCCCCCCCC1').c);
    expect(rec(c['a'])).toMatchObject({ i: 'aaaCCCCCCCC1' });
    const b = rec(c['b']);
    expect(b).not.toHaveProperty('i');
    // The auto side of the end item faces the start item: its left side, middle.
    expect(b).toEqual({ x: 400, y: 240 });
  });

  it('drops a was whose item is not included and keeps the free point', () => {
    const doc = createBoardDoc();
    fromPortable(doc, fixture('connectors'), { mode: 'copy', now: NOW, by: ACTOR });
    const board = toPortable(doc, { mode: 'paste-source', ids: ['c4CCCCCCCCC1', 'aaaCCCCCCCC1'] });
    expect(rec(rec(item(board, 'c4CCCCCCCCC1').c)['a'])).toEqual({ x: 300, y: 400 });
  });

  it('carries unknown item keys through a round trip', () => {
    const doc = createBoardDoc();
    const json = fixture('rich-text');
    const first = json.items[0];
    if (!first) throw new Error('no item');
    first['ext'] = { note: 'kept' };
    first.s = { color: 'light_green', custom: 3 };
    fromPortable(doc, json, { mode: 'copy', now: NOW, by: ACTOR });
    const back = toPortable(doc, { mode: 'export' });
    expect(item(back, first.id)['ext']).toEqual({ note: 'kept' });
    expect(item(back, first.id).s).toEqual({ color: 'light_green', custom: 3 });
  });
});

describe('fromPortable: paste', () => {
  it('regenerates ids and rewrites p and connector endpoints', () => {
    const doc = createBoardDoc();
    const result = paste(doc, fixture('frame-with-children'));
    expect(result.ids).toHaveLength(5);
    for (const id of result.ids) expect(isValidItemId(id)).toBe(true);
    for (const old of ['frmBBBBBBBB1', 'chdBBBBBBBB1']) expect(getItems(doc).has(old)).toBe(false);
    const frameId = result.idMap.get('frmBBBBBBBB1');
    const a = result.idMap.get('chdBBBBBBBB1');
    const b = result.idMap.get('chdBBBBBBBB2');
    const connector = readItem(doc, result.idMap.get('cnnBBBBBBBB1') ?? '');
    expect(readItem(doc, a ?? '')?.g[5]).toBe(frameId);
    expect(rec(connector?.c?.['a'])['i']).toBe(a);
    expect(rec(connector?.c?.['b'])['i']).toBe(b);
    expect(readItem(doc, result.idMap.get('outBBBBBBBB1') ?? '')?.g[5]).toBeNull();
  });

  it('is deterministic for a seeded rng and differs between pastes', () => {
    const one = createBoardDoc();
    const two = createBoardDoc();
    expect(paste(one, fixture('connectors')).ids).toEqual(paste(two, fixture('connectors')).ids);
    const again = paste(one, fixture('connectors'), { rng: createRng(8) });
    expect(again.ids).not.toEqual(paste(two, fixture('connectors'), { rng: createRng(9) }).ids);
  });

  it('regenerates by, ts and up for the pasting actor', () => {
    const doc = createBoardDoc();
    const result = paste(doc, fixture('rich-text'));
    for (const item of readAllItems(doc)) {
      expect(item.by).toBe(ACTOR);
      expect(item.ts).toBe(NOW);
      expect(item.up).toBe(NOW);
    }
    expect(result.ids).toHaveLength(4);
  });

  it('re-ranks z after the board max and keeps the relative order', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: 'existing0001', z: 'a7' }));
    const result = paste(doc, fixture('all-item-types'));
    const added = result.ids.map((id) => readItem(doc, id) as BoardItem);
    for (const entry of added) expect(compareKeys(entry.z, 'a7')).toBe(1);
    for (let i = 1; i < added.length; i += 1) {
      expect(compareKeys((added[i - 1] as BoardItem).z, (added[i] as BoardItem).z)).toBe(-1);
    }
    expect(added.map((entry) => entry.t)).toEqual(
      fixture('all-item-types').items.map((entry) => entry.t),
    );
  });

  it('orders by z when every item has one and by array order otherwise', () => {
    const doc = createBoardDoc();
    const board = fixture('rich-text');
    board.items.reverse();
    const result = paste(doc, board);
    expect(result.ids.map((id) => readItem(doc, id)?.t)).toEqual([
      'sticky',
      'text',
      'card',
      'shape',
    ]);
    const noZ = fixture('rich-text');
    noZ.items.reverse();
    for (const entry of noZ.items) delete entry.z;
    const ordered = readAllItems(
      (() => {
        const d = createBoardDoc();
        paste(d, noZ);
        return d;
      })(),
    );
    expect(ordered.map((entry) => entry.t)).toEqual(['shape', 'card', 'text', 'sticky']);
  });

  it('re-ranks pr to follow the last presented frame of the board', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: 'frameexist01', t: 'frame', pr: 'a5' }));
    const result = paste(doc, fixture('presentation'));
    const prs = result.ids
      .map((id) => readItem(doc, id))
      .filter((entry): entry is BoardItem => entry?.t === 'frame')
      .map((entry) => entry.pr);
    expect(prs).toHaveLength(4);
    expect(prs.filter((pr) => pr !== null)).toHaveLength(3);
    const presented = prs.filter((pr): pr is string => pr !== null);
    for (const pr of presented) expect(compareKeys(pr, 'a5')).toBe(1);
    // Relative order of the source: Problem (a0), Solution (a1), Ask (a2).
    expect(presented).toEqual([...presented].sort(compareKeys));
    const titles = result.ids
      .map((id) => readItem(doc, id))
      .filter((entry): entry is BoardItem => entry?.t === 'frame' && entry.pr !== null)
      .sort((a, b) => compareKeys(a.pr ?? '', b.pr ?? ''))
      .map((entry) => entry.d['title']);
    expect(titles).toEqual(['Problem', 'Solution', 'Ask']);
  });

  it('shifts roots and free ends by the offset, but not frame children', () => {
    const doc = createBoardDoc();
    const result = paste(doc, fixture('connectors'), { offset: { x: 10, y: 20 } });
    const start = readItem(doc, result.idMap.get('aaaCCCCCCCC1') ?? '');
    expect(start?.g).toEqual([10, 20, 120, 80, 0, null]);
    const c2 = readItem(doc, result.idMap.get('c2CCCCCCCCC1') ?? '');
    expect(rec(c2?.c?.['a'])['pt']).toEqual([40, 100]);
    expect(rec(c2?.c?.['b'])).toEqual({ x: 70, y: 340 });
    expect(c2?.c?.['wp']).toEqual([[70, 180]]);
    const c3 = readItem(doc, result.idMap.get('c3CCCCCCCCC1') ?? '');
    expect(rec(c3?.c?.['a'])).toEqual({ x: 610, y: 60 });
    const c4 = readItem(doc, result.idMap.get('c4CCCCCCCCC1') ?? '');
    expect(rec(c4?.c?.['a'])).toEqual({
      x: 310,
      y: 420,
      was: { i: result.idMap.get('bbbCCCCCCCC1'), s: 'b', o: 0.5 },
    });

    const framed = createBoardDoc();
    const second = paste(framed, fixture('frame-with-children'), { offset: { x: 50, y: 50 } });
    expect(readItem(framed, second.idMap.get('frmBBBBBBBB1') ?? '')?.g).toEqual([
      150,
      150,
      600,
      400,
      0,
      null,
    ]);
    expect(readItem(framed, second.idMap.get('chdBBBBBBBB1') ?? '')?.g.slice(0, 2)).toEqual([
      20, 40,
    ]);
  });

  it('pastes a selection into the same board next to the original', () => {
    const doc = createBoardDoc();
    fromPortable(doc, fixture('frame-with-children'), { mode: 'copy', now: NOW, by: ACTOR });
    const source = toPortable(doc, { mode: 'paste-source', ids: ['frmBBBBBBBB1', 'cnnBBBBBBBB1'] });
    const result = paste(doc, source, { offset: { x: 40, y: 40 } });
    expect(result.ids).toHaveLength(4);
    expect(getItems(doc).size).toBe(9);
    const copyFrame = result.idMap.get('frmBBBBBBBB1') ?? '';
    const copyChild = result.idMap.get('chdBBBBBBBB1') ?? '';
    expect(readItem(doc, copyChild)?.g[5]).toBe(copyFrame);
    const connector = readItem(doc, result.idMap.get('cnnBBBBBBBB1') ?? '');
    expect(rec(connector?.c?.['a'])['i']).toBe(copyChild);
    // The original connector still points at the original children.
    expect(rec(readItem(doc, 'cnnBBBBBBBB1')?.c?.['a'])['i']).toBe('chdBBBBBBBB1');
  });
});

describe('fromPortable: template and copy', () => {
  it('template regenerates ids and keeps pr', () => {
    const doc = createBoardDoc();
    const result = fromPortable(doc, fixture('presentation'), {
      mode: 'template',
      now: NOW,
      by: ACTOR,
      rng: createRng(3),
    });
    const frames = result.ids
      .map((id) => readItem(doc, id))
      .filter((entry): entry is BoardItem => entry?.t === 'frame');
    expect(frames.map((entry) => entry.pr)).toEqual(['a0', 'a1', null, 'a2']);
    expect(getItems(doc).has('frmEEEEEEEE1')).toBe(false);
  });

  it('copy keeps ids and refuses ids that exist on the board', () => {
    const doc = createBoardDoc();
    const json = fixture('connectors');
    fromPortable(doc, json, { mode: 'copy', now: NOW, by: ACTOR });
    expect(readItem(doc, 'aaaCCCCCCCC1')?.z).toBe('a0');
    expectCode(
      () => fromPortable(doc, json, { mode: 'copy', now: NOW, by: ACTOR }),
      'duplicate-id',
    );
    expect(getItems(doc).size).toBe(6);
  });
});

describe('fromPortable: rich text and unknown keys', () => {
  it('turns Markdown into the text fragment', () => {
    const doc = createBoardDoc();
    const result = paste(doc, fixture('rich-text'));
    const id = result.idMap.get('rchDDDDDDDD2') ?? '';
    const tx = getItems(doc).get(id)?.get('tx');
    expect(tx).toBeInstanceOf(Y.XmlFragment);
    const blocks = getRichText(tx as Y.XmlFragment);
    expect(blocks).toHaveLength(4);
    expect(blocks[3]?.kind).toBe('bulletList');
    expect(readItem(doc, id)?.text).toBe(
      'See the brief and T-12 for details\n\nSecond paragraph\nfirst bullet with bold\nsecond bullet linking D-3',
    );
  });

  it('stores unknown item keys on the item and keeps unknown keys of s, d and c', () => {
    const doc = createBoardDoc();
    const json = {
      format: 'harness-board',
      version: 1,
      items: [
        {
          id: 'extraKey0001',
          t: 'shape',
          x: 0,
          y: 0,
          w: 10,
          h: 10,
          r: 0,
          s: { future: true },
          d: { kind: 'rect', more: [1] },
          text: '',
          vendor: { n: 1 },
        },
      ],
    };
    paste(doc, json);
    const back = toPortable(doc, { mode: 'export' }).items[0];
    expect(back?.['vendor']).toEqual({ n: 1 });
    expect(back?.s).toEqual({ future: true });
    expect(back?.d).toEqual({ kind: 'rect', more: [1] });
  });

  it('ignores text on a type without text', () => {
    const doc = createBoardDoc();
    const json = fixture('all-item-types');
    const frame = item(json, 'frmAAAAAAAA1');
    frame.text = 'ignored';
    const result = paste(doc, json);
    const id = result.idMap.get('frmAAAAAAAA1') ?? '';
    expect(readItem(doc, id)?.text).toBe('');
  });
});

describe('fromPortable: agent payloads with temporary ids', () => {
  const payload: { format: string; version: number; items: PortableItem[] } = {
    format: 'harness-board',
    version: 1,
    items: [
      { id: 'a', t: 'sticky', x: 0, y: 0, w: 100, h: 100, r: 0, s: {}, d: {}, text: 'One' },
      { id: 'b', t: 'sticky', x: 300, y: 0, w: 100, h: 100, r: 0, s: {}, d: {}, text: 'Two' },
      {
        id: 'link',
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        r: 0,
        s: {},
        d: {},
        text: '',
        c: { a: { i: 'a', s: 'r', o: 0.5 }, b: { i: 'b', s: 'l', o: 0.5 }, shape: 'straight' },
      },
    ],
  };

  it('is refused by default and accepted with allowTemporaryIds', () => {
    const doc = createBoardDoc();
    expectCode(() => paste(doc, payload), 'invalid-id');
    expect(getItems(doc).size).toBe(0);
    const result = paste(doc, payload, { allowTemporaryIds: true });
    const connector = readItem(doc, result.idMap.get('link') ?? '');
    expect(rec(connector?.c?.['a'])['i']).toBe(result.idMap.get('a'));
    expect(rec(connector?.c?.['b'])['i']).toBe(result.idMap.get('b'));
    for (const id of result.ids) expect(isValidItemId(id)).toBe(true);
  });

  it('attaches to an existing board item by its real id', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: 'realItem0001' }));
    const json = structuredClone(payload);
    const link = json.items[2];
    if (!link?.c) throw new Error('no connector');
    link.c.b = { i: 'realItem0001', s: 'l', o: 0.5 };
    const result = paste(doc, json, { allowTemporaryIds: true });
    const connector = readItem(doc, result.idMap.get('link') ?? '');
    expect(rec(connector?.c?.['b'])['i']).toBe('realItem0001');
  });

  it('turns an unknown endpoint with a pt hint into a free end and refuses one without', () => {
    const doc = createBoardDoc();
    const json = structuredClone(payload);
    const link = json.items[2];
    if (!link?.c) throw new Error('no connector');
    link.c.b = { i: 'ghost', s: 'l', o: 0.5, pt: [5, 6] };
    const result = paste(doc, json, { allowTemporaryIds: true });
    expect(rec(readItem(doc, result.idMap.get('link') ?? '')?.c?.['b'])).toEqual({ x: 5, y: 6 });
    link.c.b = { i: 'ghost', s: 'l', o: 0.5 };
    const empty = createBoardDoc();
    expectCode(() => paste(empty, json, { allowTemporaryIds: true }), 'dangling-reference');
    expect(getItems(empty).size).toBe(0);
  });
});

describe('fromPortable: rejection', () => {
  it('rejects an unknown format and version with typed errors', () => {
    const doc = createBoardDoc();
    expectCode(() => paste(doc, { format: 'miro', version: 1, items: [] }), 'unsupported-format');
    expectCode(
      () => paste(doc, { format: 'harness-board', version: 2, items: [] }),
      'unsupported-version',
    );
    expectCode(() => paste(doc, { format: 'harness-board', items: [] }), 'unsupported-version');
    expectCode(() => paste(doc, 'text'), 'invalid');
    expectCode(() => paste(doc, null), 'invalid');
  });

  it('rejects structural problems and lists them', () => {
    const doc = createBoardDoc();
    const error = expectCode(
      () =>
        paste(doc, {
          format: 'harness-board',
          version: 1,
          items: [{ id: 'abcdefghijkl', t: 'blob', x: 'a' }],
        }),
      'invalid',
    );
    expect(error.details.join('\n')).toContain('items[0].t');
    expect(error.details.join('\n')).toContain('items[0].x');
    expect(error.details.join('\n')).toContain('items[0].s is required');
  });

  it('rejects duplicate ids and ids outside the grammar', () => {
    const doc = createBoardDoc();
    const json = fixture('rich-text');
    const first = json.items[0];
    const second = json.items[1];
    if (!first || !second) throw new Error('no items');
    second.id = first.id;
    expectCode(() => paste(doc, json), 'duplicate-id');
    second.id = 'short';
    expectCode(() => paste(doc, json), 'invalid-id');
    second.id = 'has space!!!';
    expectCode(() => paste(doc, json), 'invalid');
    expect(getItems(doc).size).toBe(0);
  });

  it('rejects a negative size, a dangling parent and an over-long text without writing', () => {
    const doc = createBoardDoc();
    const negative = fixture('rich-text');
    const first = negative.items[0];
    if (!first) throw new Error('no item');
    first.w = -1;
    expectCode(() => paste(doc, negative), 'invalid');
    const dangling = fixture('frame-with-children');
    dangling.items = dangling.items.filter((entry) => entry.t !== 'frame');
    expectCode(() => paste(doc, dangling), 'dangling-reference');
    const long = fixture('rich-text');
    const sticky = long.items[0];
    if (!sticky) throw new Error('no item');
    sticky.text = 'x'.repeat(20_001);
    expectCode(() => paste(doc, long), 'invalid');
    expect(getItems(doc).size).toBe(0);
  });

  it('keeps an existing frame as the parent of a pasted child by its real id', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: 'realFrame001', t: 'frame', g: [100, 100, 500, 500, 0, null] }));
    const json = {
      format: 'harness-board',
      version: 1,
      items: [
        {
          id: 'abcdefghijkl',
          t: 'sticky',
          x: 10,
          y: 10,
          w: 50,
          h: 50,
          r: 0,
          p: 'realFrame001',
          s: {},
          d: {},
          text: '',
        },
      ],
    };
    const result = paste(doc, json, { offset: { x: 99, y: 99 } });
    expect(readItem(doc, result.ids[0] ?? '')?.g).toEqual([10, 10, 50, 50, 0, 'realFrame001']);
  });
});

describe('partial connector copy keeps the rendered endpoint', () => {
  it('converts an auto end on a rotated item to the point the router drew', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: 'rotAAAAAAAA1', g: [0, 0, 100, 100, 90, null], z: 'a0' }));
    addItem(doc, makeItem({ id: 'rotBBBBBBBB1', g: [300, 0, 100, 60, 0, null], z: 'a1' }));
    addItem(
      doc,
      makeItem({
        id: 'rotCCCCCCCC1',
        t: 'connector',
        z: 'a2',
        c: {
          a: { i: 'rotAAAAAAAA1', s: 'auto', o: 0.5 },
          b: { i: 'rotBBBBBBBB1', s: 'auto', o: 0.5 },
        },
      }),
    );
    const byId = indexById(readAllItems(doc));
    const connector = byId.get('rotCCCCCCCC1');
    const resolved = connector ? resolveConnectorItem(connector, byId) : undefined;
    if (!resolved) throw new Error('unresolved');
    const board = toPortable(doc, { mode: 'paste-source', ids: ['rotCCCCCCCC1', 'rotBBBBBBBB1'] });
    const out = board.items.find((item) => item.id === 'rotCCCCCCCC1');
    const a = out?.c?.['a'] as { x: number; y: number };
    expect(a.x).toBeCloseTo(resolved.start.point.x, 9);
    expect(a.y).toBeCloseTo(resolved.start.point.y, 9);
  });
});

describe('connector label round trip', () => {
  function labelled(): Y.Doc {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: 'lblAAAAAAAA1', g: [0, 0, 100, 100, 0, null], z: 'a0' }));
    addItem(doc, makeItem({ id: 'lblBBBBBBBB1', g: [300, 0, 100, 100, 0, null], z: 'a1' }));
    addItem(
      doc,
      makeItem({
        id: 'lblCCCCCCCC1',
        t: 'connector',
        z: 'a2',
        c: {
          a: { i: 'lblAAAAAAAA1', s: 'r', o: 0.5 },
          b: { i: 'lblBBBBBBBB1', s: 'l', o: 0.5 },
        },
      }),
    );
    const c = getItems(doc).get('lblCCCCCCCC1')?.get('c') as Y.Map<unknown>;
    const fragment = new Y.XmlFragment();
    c.set('lb', fragment);
    setFragmentFromMarkdown(fragment, 'needs **review** [[T-12]]');
    return doc;
  }

  it('exports c.lb as Markdown and imports it back as a fragment', () => {
    const board = toPortable(labelled(), { mode: 'export' });
    const out = board.items.find((item) => item.id === 'lblCCCCCCCC1');
    expect(out?.c?.['lb']).toBe('needs **review** [[T-12]]');
    expect(validatePortableBoard(board).ok).toBe(true);
    const target = createBoardDoc();
    fromPortable(target, board, { mode: 'copy', now: NOW, by: ACTOR });
    const c = getItems(target).get('lblCCCCCCCC1')?.get('c');
    const lb: unknown = c instanceof Y.Map ? c.get('lb') : undefined;
    expect(lb).toBeInstanceOf(Y.XmlFragment);
    if (!(lb instanceof Y.XmlFragment)) throw new Error('not a fragment');
    expect(fragmentToMarkdown(lb)).toBe('needs **review** [[T-12]]');
    expect(toPortable(target, { mode: 'export' })).toEqual(board);
  });

  it('keeps the label of a connector pasted without its endpoints', () => {
    const board = toPortable(labelled(), { mode: 'paste-source', ids: ['lblCCCCCCCC1'] });
    expect(board.items[0]?.c?.['lb']).toBe('needs **review** [[T-12]]');
  });
});
