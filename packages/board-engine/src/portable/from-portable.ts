import * as Y from 'yjs';
import { LOCAL_ORIGIN, getItems } from '../model/doc.ts';
import { isValidItemId, newItemId } from '../model/ids.ts';
import type { Rng } from '../model/ids.ts';
import { addItem } from '../model/items.ts';
import type { AddItemSpec } from '../model/items.ts';
import { MAX_FRAMES, MAX_ITEMS, MAX_TEXT_CHARS, countBoard } from '../model/limits.ts';
import { compareKeys, generateNKeysBetween, isValidRank } from '../model/rank.ts';
import { setRichText } from '../model/text.ts';
import type { InlineNode, TextBlock } from '../model/text.ts';
import type { Geometry } from '../model/types.ts';
import { isRecord, typeHasText } from '../model/types.ts';
import { validateItem } from '../model/validate.ts';
import { markdownToBlocks } from './markdown.ts';
import {
  PORTABLE_FORMAT,
  PORTABLE_FORMAT_NEW,
  PORTABLE_VERSION,
  PortableError,
  validatePortableBoard,
} from './types.ts';
import type { PortableItem } from './types.ts';

/**
 * - `paste`: ids regenerated, `z` and `pr` re-ranked after the board's last ones, offset applied.
 * - `template`: ids regenerated, `z` re-ranked after the board's last one, `pr` kept.
 * - `copy`: board copy; ids, `pr` and (valid) `z` kept, so ids must not collide with the board.
 */
export type InsertMode = 'paste' | 'template' | 'copy';

export interface FromPortableOptions {
  mode: InsertMode;
  /** Time in ms for `ts` and `up`. */
  now: number;
  /** The acting user or agent (`by`). */
  by: string;
  rng?: Rng;
  /** Rank to insert after; undefined means the board's current maximum `z`, null means none. */
  afterZ?: string | null;
  /** Rank to follow for re-ranked `pr`; undefined means the board's maximum `pr`. */
  afterPr?: string | null;
  /** Shift of the world-space roots (and free connector ends) of the payload. */
  offset?: { x: number; y: number };
  /** Accept temporary ids (`[A-Za-z0-9_-]{1,64}`), as agent `add_items` sends. */
  allowTemporaryIds?: boolean;
  origin?: unknown;
}

export interface FromPortableResult {
  /** Ids of the inserted items, in `(z, id)` order of the payload. */
  ids: string[];
  /** Payload id to the id used in the board (identity for `copy`). */
  idMap: Map<string, string>;
}

type Rec = Record<string, unknown>;

function maxKey(keys: Iterable<string>): string | null {
  let best: string | null = null;
  for (const key of keys) if (isValidRank(key) && (best === null || key > best)) best = key;
  return best;
}

function boardKeys(doc: Y.Doc, key: 'z' | 'pr'): string[] {
  const keys: string[] = [];
  getItems(doc).forEach((item) => {
    const value = item.get(key);
    if (typeof value === 'string') keys.push(value);
  });
  return keys;
}

function orderPayload(items: readonly PortableItem[]): PortableItem[] {
  const indexed = items.map((item, index) => ({ item, index }));
  if (items.every((item) => typeof item.z === 'string')) {
    indexed.sort(
      (a, b) =>
        compareKeys(a.item.z ?? '', b.item.z ?? '') ||
        compareKeys(a.item.id, b.item.id) ||
        a.index - b.index,
    );
  }
  return indexed.map((entry) => entry.item);
}

function shiftPoint(value: unknown, dx: number, dy: number): unknown {
  if (Array.isArray(value) && value.length === 2) {
    const [x, y] = value as unknown[];
    if (typeof x === 'number' && typeof y === 'number') return [x + dx, y + dy];
  }
  if (isRecord(value) && typeof value['x'] === 'number' && typeof value['y'] === 'number') {
    return { ...value, x: value['x'] + dx, y: value['y'] + dy };
  }
  return value;
}

interface Context {
  idMap: Map<string, string>;
  shifted: ReadonlySet<string>;
  doc: Y.Doc;
  dx: number;
  dy: number;
}

function mapId(ctx: Context, id: string): string | undefined {
  const mapped = ctx.idMap.get(id);
  if (mapped !== undefined) return mapped;
  return getItems(ctx.doc).has(id) ? id : undefined;
}

function rewriteEndpoint(ctx: Context, value: unknown, where: string): unknown {
  if (!isRecord(value)) return value;
  if (typeof value['i'] === 'string') {
    const id = value['i'];
    const mapped = mapId(ctx, id);
    if (mapped === undefined) {
      const pt: unknown = value['pt'];
      if (Array.isArray(pt) && pt.length === 2) {
        const point = shiftPoint(pt, ctx.dx, ctx.dy) as [number, number];
        return { x: point[0], y: point[1] };
      }
      throw new PortableError('dangling-reference', `${where} refers to unknown item ${id}`);
    }
    const next: Rec = { ...value, i: mapped };
    if (ctx.shifted.has(id) && next['pt'] !== undefined) {
      next['pt'] = shiftPoint(next['pt'], ctx.dx, ctx.dy);
    }
    return next;
  }
  const next: Rec = { ...value };
  const { x, y } = value;
  if (typeof x === 'number' && typeof y === 'number') {
    next['x'] = x + ctx.dx;
    next['y'] = y + ctx.dy;
  }
  const was = next['was'];
  if (isRecord(was)) {
    const mapped = typeof was['i'] === 'string' ? ctx.idMap.get(was['i']) : undefined;
    if (mapped === undefined) delete next['was'];
    else next['was'] = { ...was, i: mapped };
  }
  return next;
}

function rewriteConnector(ctx: Context, c: Rec, where: string): Rec {
  const next: Rec = { ...c };
  if (c['a'] !== undefined) next['a'] = rewriteEndpoint(ctx, c['a'], `${where}.c.a`);
  if (c['b'] !== undefined) next['b'] = rewriteEndpoint(ctx, c['b'], `${where}.c.b`);
  const wp = c['wp'];
  if (Array.isArray(wp)) {
    next['wp'] = (wp as unknown[]).map((point) => shiftPoint(point, ctx.dx, ctx.dy));
  }
  return next;
}

function rewriteWas(ctx: Context, was: Rec): Rec | undefined {
  const out: Rec = { ...was };
  if (typeof was['i'] === 'string') {
    const mapped = ctx.idMap.get(was['i']);
    if (mapped === undefined) return undefined;
    out['i'] = mapped;
  }
  for (const key of ['a', 'b']) {
    const end = was[key];
    if (isRecord(end) && typeof end['i'] === 'string') {
      const mapped = ctx.idMap.get(end['i']);
      if (mapped === undefined) Reflect.deleteProperty(out, key);
      else out[key] = { ...end, i: mapped };
    }
  }
  return out;
}

function checkPayload(
  doc: Y.Doc,
  items: readonly PortableItem[],
  options: FromPortableOptions,
): void {
  const seen = new Set<string>();
  const existing = getItems(doc);
  let frames = 0;
  for (const item of items) {
    if (!options.allowTemporaryIds && !isValidItemId(item.id)) {
      throw new PortableError('invalid-id', `id ${String(item.id)} is outside the item id grammar`);
    }
    if (seen.has(item.id)) throw new PortableError('duplicate-id', `duplicate id ${item.id}`);
    seen.add(item.id);
    if (options.mode === 'copy' && existing.has(item.id)) {
      throw new PortableError('duplicate-id', `id ${item.id} already exists on the board`);
    }
    if (item.t === 'frame') frames += 1;
  }
  const counts = countBoard(doc);
  if (counts.items + items.length > MAX_ITEMS) {
    throw new PortableError('limit', `the board would exceed ${MAX_ITEMS} items`);
  }
  if (counts.frames + frames > MAX_FRAMES) {
    throw new PortableError('limit', `the board would exceed ${MAX_FRAMES} frames`);
  }
}

function geometryOf(item: PortableItem, parent: string | null, dx: number, dy: number): Geometry {
  const root = parent === null && item.t !== 'connector';
  return [item.x + (root ? dx : 0), item.y + (root ? dy : 0), item.w, item.h, item.r, parent];
}

function blocksPlainLength(blocks: readonly TextBlock[]): number {
  const inline = (nodes: readonly InlineNode[]): number =>
    nodes.reduce(
      (sum, node) => sum + (node.kind === 'text' ? node.text.length : node.label.length),
      0,
    );
  return blocks.reduce(
    (sum, block) =>
      sum +
      (block.kind === 'paragraph'
        ? inline(block.content)
        : block.items.reduce((inner, item) => inner + inline(item), 0)),
    0,
  );
}

const KNOWN_ITEM_KEYS = [
  'id',
  't',
  'x',
  'y',
  'w',
  'h',
  'r',
  'z',
  'p',
  'lock',
  'pr',
  's',
  'd',
  'text',
  'c',
  'was',
];

/**
 * Inserts portable board JSON into the document in one transaction. Throws a `PortableError`
 * (`unsupported-format`, `unsupported-version`, `invalid`, `invalid-id`, `duplicate-id`,
 * `dangling-reference` or `limit`) and writes nothing when the payload is not acceptable.
 * Text on item types without text is ignored; unknown item keys are stored on the item.
 */
export function fromPortable(
  doc: Y.Doc,
  json: unknown,
  options: FromPortableOptions,
): FromPortableResult {
  if (
    isRecord(json) &&
    json['format'] !== PORTABLE_FORMAT &&
    json['format'] !== PORTABLE_FORMAT_NEW
  ) {
    throw new PortableError('unsupported-format', `format must be "${PORTABLE_FORMAT}"`);
  }
  if (isRecord(json) && json['version'] !== PORTABLE_VERSION) {
    throw new PortableError(
      'unsupported-version',
      `version ${String(json['version'])} is not supported`,
    );
  }
  const structure = validatePortableBoard(json);
  if (!structure.ok)
    throw new PortableError('invalid', 'not a harness-board v1 document', structure.errors);
  const board = json as { items: PortableItem[] };
  const items = orderPayload(board.items);
  checkPayload(doc, items, options);

  const errors: string[] = [];
  for (const item of items) {
    const checked = validateItem({
      id: options.allowTemporaryIds ? 'x'.repeat(12) : item.id,
      t: item.t,
      g: [item.x, item.y, item.w, item.h, item.r, item.p ?? null],
      z: item.z ?? 'a0',
      s: item.s,
      d: item.d,
      ...(item.c === undefined ? {} : { c: item.c }),
      ...(item.lock === undefined ? {} : { lock: item.lock }),
    });
    for (const message of checked.errors) errors.push(`${item.id}: ${message}`);
  }
  if (errors.length > 0) throw new PortableError('invalid', 'an item is not valid', errors);

  const regenerate = options.mode !== 'copy';
  const used = new Set<string>(getItems(doc).keys());
  const idMap = new Map<string, string>();
  for (const item of items) {
    if (!regenerate) {
      idMap.set(item.id, item.id);
      continue;
    }
    let id = newItemId(options.rng);
    while (used.has(id)) id = newItemId(options.rng);
    used.add(id);
    idMap.set(item.id, id);
  }

  const offset = options.offset ?? { x: 0, y: 0 };
  const payloadIds = new Set(items.map((item) => item.id));
  const shifted = new Set(
    items
      .filter((item) => item.p === undefined || item.p === null || payloadIds.has(item.p))
      .map((item) => item.id),
  );
  const ctx: Context = { idMap, shifted, doc, dx: offset.x, dy: offset.y };

  // Ranks. `z` is relative order; it is re-ranked after the board's last key, except on a board
  // copy where valid keys are kept.
  const afterZ = options.afterZ === undefined ? maxKey(boardKeys(doc, 'z')) : options.afterZ;
  const keepZ =
    options.mode === 'copy' && items.every((item) => item.z !== undefined && isValidRank(item.z));
  const zs: string[] = keepZ
    ? items.map((item) => item.z ?? 'a0')
    : generateNKeysBetween(afterZ, null, items.length);
  const afterPr = options.afterPr === undefined ? maxKey(boardKeys(doc, 'pr')) : options.afterPr;
  const prsIn = items.map((item) => (typeof item.pr === 'string' ? item.pr : undefined));
  const prOrder = prsIn
    .map((pr, index) => ({ pr, index }))
    .filter((entry) => entry.pr !== undefined)
    .sort((a, b) => compareKeys(a.pr ?? '', b.pr ?? '') || a.index - b.index);
  const keepPr = options.mode !== 'paste' && prOrder.every((entry) => isValidRank(entry.pr ?? ''));
  const prs = new Map<number, string>();
  if (keepPr) {
    for (const entry of prOrder) prs.set(entry.index, entry.pr ?? '');
  } else {
    const fresh = generateNKeysBetween(
      options.mode === 'paste' ? afterPr : null,
      null,
      prOrder.length,
    );
    prOrder.forEach((entry, position) => {
      const key = fresh[position];
      if (key !== undefined) prs.set(entry.index, key);
    });
  }

  const known = new Set(KNOWN_ITEM_KEYS);
  // Everything that can fail is resolved before the first write, so a rejected payload writes
  // nothing.
  interface Prepared {
    spec: AddItemSpec;
    blocks: TextBlock[];
    label: TextBlock[];
    was: Rec | undefined;
    extras: [string, unknown][];
  }
  const prepared: Prepared[] = items.map((item, index) => {
    let parent: string | null = null;
    if (item.p !== undefined && item.p !== null) {
      parent = mapId(ctx, item.p) ?? null;
      if (parent === null) {
        throw new PortableError(
          'dangling-reference',
          `${item.id}.p refers to unknown item ${item.p}`,
        );
      }
    }
    const c =
      item.t === 'connector' || item.c !== undefined
        ? rewriteConnector(ctx, item.c ?? {}, item.id)
        : undefined;
    const blocks = typeHasText(item.t) && item.text !== '' ? markdownToBlocks(item.text) : [];
    if (blocksPlainLength(blocks) > MAX_TEXT_CHARS) {
      throw new PortableError(
        'invalid',
        `${item.id}: text is longer than ${MAX_TEXT_CHARS} characters`,
      );
    }
    const labelSource = c?.['lb'];
    const label = typeof labelSource === 'string' ? markdownToBlocks(labelSource) : [];
    if (blocksPlainLength(label) > MAX_TEXT_CHARS) {
      throw new PortableError(
        'invalid',
        `${item.id}: label is longer than ${MAX_TEXT_CHARS} characters`,
      );
    }
    if (c !== undefined) Reflect.deleteProperty(c, 'lb');
    const pr = prs.get(index);
    const spec: AddItemSpec = {
      id: ctx.idMap.get(item.id) ?? item.id,
      t: item.t,
      g: geometryOf(item, parent, ctx.dx, ctx.dy),
      z: zs[index] ?? 'a0',
      by: options.by,
      ts: options.now,
      up: options.now,
      s: item.s,
      d: item.d,
    };
    if (item.lock === true) spec.lock = true;
    if (c !== undefined) spec.c = c;
    if (pr !== undefined) spec.pr = pr;
    return {
      spec,
      blocks,
      label,
      was: item.was === undefined ? undefined : rewriteWas(ctx, item.was),
      extras: Object.entries(item).filter(([key, value]) => !known.has(key) && value !== undefined),
    };
  });

  const origin = options.origin ?? LOCAL_ORIGIN;
  const itemsMap = getItems(doc);
  doc.transact(() => {
    for (const entry of prepared) {
      const id = addItem(doc, entry.spec, origin);
      const map = itemsMap.get(id);
      if (!map) continue;
      const tx = map.get('tx');
      if (tx instanceof Y.XmlFragment && entry.blocks.length > 0) setRichText(tx, entry.blocks);
      const cMap = map.get('c');
      if (cMap instanceof Y.Map && entry.label.length > 0) {
        const lb = new Y.XmlFragment();
        cMap.set('lb', lb);
        setRichText(lb, entry.label);
      }
      if (entry.was) map.set('was', entry.was);
      for (const [key, value] of entry.extras) map.set(key, value);
    }
  }, origin);
  return { ids: prepared.map((entry) => entry.spec.id ?? ''), idMap };
}
