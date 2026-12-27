import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { createBoardDoc } from '../model/doc.ts';
import {
  addCol,
  addRow,
  createItem,
  createStroke,
  setCell,
  setEmbedPreview,
  setTags,
} from '../store/commands.ts';
import { makeStore, must } from '../store/fixtures.ts';
import { fromPortable } from './from-portable.ts';
import { toPortable } from './to-portable.ts';
import { PortableError, validatePortableBoard } from './types.ts';
import type { PortableBoard } from './types.ts';

const NOW = 1_800_000_000_000;
const ACTOR = 'user:00000000-0000-7000-8000-0000000000aa';

function fixture(): PortableBoard {
  const url = new URL('../../fixtures/portable/all-item-types.json', import.meta.url);
  return JSON.parse(readFileSync(url, 'utf8')) as PortableBoard;
}

function board(overrides: Record<string, unknown>): unknown {
  return {
    format: 'harness-board',
    version: 1,
    items: [
      {
        id: 'abcdefghijkl',
        t: 'sticky',
        x: 0,
        y: 0,
        w: 10,
        h: 10,
        r: 0,
        s: {},
        d: {},
        text: '',
        ...overrides,
      },
    ],
  };
}

function refused(json: unknown): boolean {
  try {
    fromPortable(createBoardDoc(), json, { mode: 'copy', now: NOW, by: ACTOR });
  } catch (error) {
    expect(error).toBeInstanceOf(PortableError);
    expect((error as PortableError).code).toBe('invalid');
    return true;
  }
  return false;
}

describe('the corrected all-item-types fixture', () => {
  it('uses d.file, s.shape and flat stroke points with a base space', () => {
    const items = fixture().items;
    const byType = (type: string): Record<string, unknown>[] =>
      items.filter((entry) => entry.t === type).map((entry) => entry.d);
    for (const entry of items) {
      expect('asset' in entry.d, entry.id).toBe(false);
      expect('kind' in entry.d, entry.id).toBe(false);
    }
    expect(byType('image')[0]).toMatchObject({ file: 'asset-0001' });
    expect(byType('file')[0]).toMatchObject({ file: 'asset-0002', name: 'brief.pdf', size: 48213 });
    expect(items.find((entry) => entry.t === 'shape')?.s['shape']).toBe('ellipse');
    expect(byType('stroke')[0]).toEqual({ pts: [0, 0, 30, 20, 120, 40], bw: 120, bh: 40 });
    expect(byType('table')[0]?.['cells']).toHaveLength(2);
    expect(byType('embed')[0]?.['url']).toBe('https://video.example/watch?v=demo');
  });

  it('is valid', () => {
    expect(validatePortableBoard(fixture())).toEqual({ ok: true, errors: [] });
  });
});

describe('portable round trip of the V1 kinds built with the commands', () => {
  it('reads back equal after toPortable and fromPortable', () => {
    const t = makeStore();
    const path = [
      { x: 10, y: 20 },
      { x: 60, y: 20 },
      { x: 110, y: 70 },
    ];
    must(createStroke(t.store, { points: path, color: 'red', width: 5, frame: null }));
    const table = must(createItem(t.store, 'table', { x: 200, y: 0, frame: null }));
    addRow(t.store, table);
    addCol(t.store, table, 1);
    setCell(t.store, table, 0, 0, 'Plan');
    setTags(t.store, [table], ['pricing', 'q4']);
    const url = { url: 'https://docs.example' };
    const embed = must(createItem(t.store, 'embed', { x: 0, y: 300, frame: null, d: url }));
    setEmbedPreview(t.store, embed, { title: 'Docs', description: 'Home', site: 'docs.example' });
    createItem(t.store, 'file', {
      x: 400,
      y: 300,
      frame: null,
      d: { file: 'file-1', name: 'brief.pdf', size: 2048, mime: 'application/pdf' },
    });
    createItem(t.store, 'shape', { x: 0, y: 600, frame: null, s: { shape: 'pill' } });
    const first = toPortable(t.doc, { mode: 'export' });
    expect(new Set(first.items.map((entry) => entry.t))).toEqual(
      new Set(['stroke', 'table', 'embed', 'file', 'shape']),
    );
    const copy = createBoardDoc();
    fromPortable(copy, first, { mode: 'copy', now: NOW, by: ACTOR });
    expect(toPortable(copy, { mode: 'export' })).toEqual(first);
  });
});

describe('fromPortable applies the per-kind data rules', () => {
  it('accepts well formed data of each kind', () => {
    expect(refused(board({ t: 'embed', d: { url: 'https://docs.example' } }))).toBe(false);
    expect(refused(board({ t: 'stroke', d: { pts: [0, 0, 1, 1], bw: 1, bh: 1 } }))).toBe(false);
    expect(refused(board({ t: 'table', d: { cells: [['a', 'b']] } }))).toBe(false);
  });

  it('refuses a javascript: or file: embed url', () => {
    expect(refused(board({ t: 'embed', d: { url: 'javascript:alert(1)' } }))).toBe(true);
    expect(refused(board({ t: 'embed', d: { url: 'file:///etc/passwd' } }))).toBe(true);
  });

  it('refuses a ragged table and nested stroke points', () => {
    expect(refused(board({ t: 'table', d: { cells: [['a'], ['b', 'c']] } }))).toBe(true);
    expect(refused(board({ t: 'stroke', d: { pts: [[0, 0]] } }))).toBe(true);
  });

  it('refuses an item over 16,000 characters of style and data', () => {
    expect(refused(board({ d: { blob: 'x'.repeat(16_000) } }))).toBe(true);
  });
});
