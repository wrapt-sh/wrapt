import { isValidItemId } from '../model/ids.ts';
import type { ItemType } from '../model/types.ts';
import { ITEM_TYPES, isItemType, isRecord, isSide } from '../model/types.ts';

export const PORTABLE_FORMAT = 'harness-board';
/** The tag under the new product name (ADR-0113): read next to PORTABLE_FORMAT, never written yet. */
export const PORTABLE_FORMAT_NEW = 'workplace-board';
export const PORTABLE_VERSION = 1;

/** One item of the portable board JSON; `x, y, w, h, r, p` are the flat form of `g`. */
export interface PortableItem {
  id: string;
  t: ItemType;
  x: number;
  y: number;
  w: number;
  h: number;
  r: number;
  z?: string;
  p?: string | null;
  lock?: boolean;
  pr?: string | null;
  s: Record<string, unknown>;
  d: Record<string, unknown>;
  /** Markdown subset: bold, italic, strike, links, bullet lists, `[[REF]]` chips. */
  text: string;
  c?: Record<string, unknown>;
  was?: Record<string, unknown>;
  /** Unknown keys are kept. */
  [key: string]: unknown;
}

export interface PortableBoard {
  format: typeof PORTABLE_FORMAT;
  version: typeof PORTABLE_VERSION;
  items: PortableItem[];
  [key: string]: unknown;
}

/**
 * The field lists of the portable item. The JSON Schema file lists the same names; a test keeps
 * the two equal.
 */
export const PORTABLE_BOARD_REQUIRED = ['format', 'version', 'items'] as const;
export const PORTABLE_ITEM_REQUIRED = [
  'id',
  't',
  'x',
  'y',
  'w',
  'h',
  'r',
  's',
  'd',
  'text',
] as const;
export const PORTABLE_ITEM_OPTIONAL = ['z', 'p', 'lock', 'pr', 'c', 'was'] as const;
export const PORTABLE_ENDPOINT_ATTACHED_REQUIRED = ['i'] as const;
export const PORTABLE_ENDPOINT_ATTACHED_OPTIONAL = ['s', 'o', 'pt'] as const;
export const PORTABLE_ENDPOINT_FREE_REQUIRED = ['x', 'y'] as const;
export const PORTABLE_ENDPOINT_FREE_OPTIONAL = ['was'] as const;
/** Longest accepted item id. Importers that regenerate ids accept ids up to this long. */
export const PORTABLE_ID_MAX_LENGTH = 64;

export type PortableErrorCode =
  | 'unsupported-format'
  | 'unsupported-version'
  | 'invalid'
  | 'invalid-id'
  | 'duplicate-id'
  | 'dangling-reference'
  | 'limit';

/** A typed failure of reading or inserting portable JSON. */
export class PortableError extends Error {
  readonly code: PortableErrorCode;
  readonly details: readonly string[];

  constructor(code: PortableErrorCode, message: string, details: readonly string[] = []) {
    super(message);
    this.name = 'PortableError';
    this.code = code;
    this.details = details;
  }
}

function isNum(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

const TEMP_ID_PATTERN = /^[A-Za-z0-9_-]+$/;

/** An id the schema accepts: the item id grammar, or a short temporary id (agent `add_items`). */
export function isPortableId(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    value.length <= PORTABLE_ID_MAX_LENGTH &&
    (isValidItemId(value) || TEMP_ID_PATTERN.test(value))
  );
}

function checkPoint(value: unknown): boolean {
  return Array.isArray(value) && value.length === 2 && isNum(value[0]) && isNum(value[1]);
}

function checkEndpoint(value: unknown, path: string, errors: string[]): void {
  if (!isRecord(value)) {
    errors.push(`${path} must be an object`);
    return;
  }
  if (value['i'] !== undefined) {
    if (!isPortableId(value['i'])) errors.push(`${path}.i must be an item id`);
    if (value['s'] !== undefined && !isSide(value['s'])) errors.push(`${path}.s must be a side`);
    const o = value['o'];
    if (o !== undefined && (!isNum(o) || o < 0 || o > 1)) {
      errors.push(`${path}.o must be a number from 0 to 1`);
    }
    if (value['pt'] !== undefined && !checkPoint(value['pt'])) {
      errors.push(`${path}.pt must be [x, y]`);
    }
    return;
  }
  if (!isNum(value['x']) || !isNum(value['y'])) {
    errors.push(`${path} must be attached ({i}) or free ({x, y})`);
  }
  const was = value['was'];
  if (was !== undefined) {
    if (!isRecord(was) || !isPortableId(was['i'])) errors.push(`${path}.was.i must be an item id`);
  }
}

function checkItem(value: unknown, index: number, errors: string[]): void {
  const path = `items[${index}]`;
  if (!isRecord(value)) {
    errors.push(`${path} must be an object`);
    return;
  }
  for (const key of PORTABLE_ITEM_REQUIRED) {
    if (value[key] === undefined) errors.push(`${path}.${key} is required`);
  }
  if (value['id'] !== undefined && !isPortableId(value['id'])) {
    errors.push(`${path}.id must be 1 to ${PORTABLE_ID_MAX_LENGTH} characters from [A-Za-z0-9_-]`);
  }
  if (value['t'] !== undefined && !isItemType(value['t'])) {
    errors.push(`${path}.t must be one of ${ITEM_TYPES.join(', ')}`);
  }
  for (const key of ['x', 'y', 'r'] as const) {
    if (value[key] !== undefined && !isNum(value[key]))
      errors.push(`${path}.${key} must be a number`);
  }
  for (const key of ['w', 'h'] as const) {
    const n = value[key];
    if (n !== undefined && (!isNum(n) || n < 0))
      errors.push(`${path}.${key} must be a number >= 0`);
  }
  const p = value['p'];
  if (p !== undefined && p !== null && !isPortableId(p)) {
    errors.push(`${path}.p must be an item id or null`);
  }
  const pr = value['pr'];
  if (pr !== undefined && pr !== null && (typeof pr !== 'string' || pr === '')) {
    errors.push(`${path}.pr must be a non-empty string or null`);
  }
  const z = value['z'];
  if (z !== undefined && (typeof z !== 'string' || z === '')) {
    errors.push(`${path}.z must be a non-empty string`);
  }
  if (value['lock'] !== undefined && typeof value['lock'] !== 'boolean') {
    errors.push(`${path}.lock must be a boolean`);
  }
  for (const key of ['s', 'd'] as const) {
    if (value[key] !== undefined && !isRecord(value[key]))
      errors.push(`${path}.${key} must be an object`);
  }
  if (value['text'] !== undefined && typeof value['text'] !== 'string') {
    errors.push(`${path}.text must be a string`);
  }
  const was = value['was'];
  if (was !== undefined && !isRecord(was)) errors.push(`${path}.was must be an object`);
  const c = value['c'];
  if (c !== undefined) {
    if (!isRecord(c)) {
      errors.push(`${path}.c must be an object`);
    } else {
      if (c['a'] !== undefined) checkEndpoint(c['a'], `${path}.c.a`, errors);
      if (c['b'] !== undefined) checkEndpoint(c['b'], `${path}.c.b`, errors);
      if (c['lb'] !== undefined && typeof c['lb'] !== 'string') {
        errors.push(`${path}.c.lb must be a string`);
      }
    }
  }
}

export interface PortableValidation {
  ok: boolean;
  errors: string[];
}

/**
 * Structural validator that mirrors `schema/harness-board-v1.schema.json`. It checks shape, not
 * cross-item rules (duplicate ids, dangling references): `fromPortable` does those.
 */
export function validatePortableBoard(json: unknown): PortableValidation {
  const errors: string[] = [];
  if (!isRecord(json)) return { ok: false, errors: ['board must be an object'] };
  if (json['format'] !== PORTABLE_FORMAT && json['format'] !== PORTABLE_FORMAT_NEW)
    errors.push(`format must be "${PORTABLE_FORMAT}"`);
  if (json['version'] !== PORTABLE_VERSION) errors.push(`version must be ${PORTABLE_VERSION}`);
  const items = json['items'];
  if (!Array.isArray(items)) {
    errors.push('items must be an array');
  } else {
    (items as unknown[]).forEach((item, index) => {
      checkItem(item, index, errors);
    });
  }
  return { ok: errors.length === 0, errors };
}
