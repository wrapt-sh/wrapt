import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { ITEM_TYPES, isRecord } from '../model/types.ts';
import {
  PORTABLE_BOARD_REQUIRED,
  PORTABLE_ENDPOINT_ATTACHED_OPTIONAL,
  PORTABLE_ENDPOINT_ATTACHED_REQUIRED,
  PORTABLE_ENDPOINT_FREE_OPTIONAL,
  PORTABLE_ENDPOINT_FREE_REQUIRED,
  PORTABLE_ITEM_OPTIONAL,
  PORTABLE_ITEM_REQUIRED,
  validatePortableBoard,
} from './types.ts';

type Json = Record<string, unknown>;

function load(url: URL): unknown {
  return JSON.parse(readFileSync(url, 'utf8'));
}

const schema = load(new URL('../../schema/harness-board-v1.schema.json', import.meta.url)) as Json;
const defs = schema['$defs'] as Json;

function obj(value: unknown): Json {
  if (!isRecord(value)) throw new Error('expected an object');
  return value;
}

function names(value: unknown): string[] {
  return Object.keys(obj(value)).sort();
}

function sorted(list: readonly string[]): string[] {
  return [...list].sort();
}

function resolveRef(ref: string): Json {
  const prefix = '#/$defs/';
  if (!ref.startsWith(prefix)) throw new Error(`unsupported $ref ${ref}`);
  return obj(defs[ref.slice(prefix.length)]);
}

// A small JSON Schema 2020-12 checker for the keywords this schema uses.
function check(node: Json, value: unknown): boolean {
  const ref = node['$ref'];
  if (typeof ref === 'string') return check(resolveRef(ref), value);
  if ('const' in node && node['const'] !== value) return false;
  const choices = node['enum'];
  if (Array.isArray(choices) && !choices.includes(value)) return false;
  const anyOf = node['anyOf'];
  if (Array.isArray(anyOf) && !anyOf.some((sub) => check(obj(sub), value))) return false;
  const oneOf = node['oneOf'];
  if (Array.isArray(oneOf) && oneOf.filter((sub) => check(obj(sub), value)).length !== 1)
    return false;
  const type = node['type'];
  if (type === 'object' && !isRecord(value)) return false;
  if (type === 'array' && !Array.isArray(value)) return false;
  if (type === 'string' && typeof value !== 'string') return false;
  if (type === 'boolean' && typeof value !== 'boolean') return false;
  if (type === 'null' && value !== null) return false;
  if (type === 'number' && (typeof value !== 'number' || !Number.isFinite(value))) return false;
  if (typeof value === 'number') {
    if (typeof node['minimum'] === 'number' && value < node['minimum']) return false;
    if (typeof node['maximum'] === 'number' && value > node['maximum']) return false;
  }
  if (typeof value === 'string') {
    if (typeof node['minLength'] === 'number' && value.length < node['minLength']) return false;
    if (typeof node['maxLength'] === 'number' && value.length > node['maxLength']) return false;
    if (typeof node['pattern'] === 'string' && !new RegExp(node['pattern']).test(value))
      return false;
  }
  if (isRecord(value)) {
    const required = node['required'];
    if (Array.isArray(required) && required.some((key) => value[String(key)] === undefined))
      return false;
    const properties = node['properties'];
    if (isRecord(properties)) {
      for (const [key, sub] of Object.entries(properties)) {
        if (value[key] !== undefined && !check(obj(sub), value[key])) return false;
      }
    }
  }
  if (Array.isArray(value)) {
    if (typeof node['minItems'] === 'number' && value.length < node['minItems']) return false;
    const prefix = node['prefixItems'];
    const items = node['items'];
    const fixed = Array.isArray(prefix) ? prefix.length : 0;
    if (Array.isArray(prefix)) {
      for (let i = 0; i < Math.min(fixed, value.length); i += 1) {
        if (!check(obj(prefix[i]), value[i])) return false;
      }
    }
    if (items === false && value.length > fixed) return false;
    if (isRecord(items)) {
      for (const entry of value.slice(fixed)) if (!check(items, entry)) return false;
    }
  }
  return true;
}

describe('schema file', () => {
  it('is a 2020-12 schema for harness-board v1', () => {
    expect(schema['$schema']).toBe('https://json-schema.org/draft/2020-12/schema');
    expect(obj(obj(schema['properties'])['format'])['const']).toBe('harness-board');
    expect(obj(obj(schema['properties'])['version'])['const']).toBe(1);
  });

  it('lists the same fields as the validator', () => {
    expect(sorted(schema['required'] as string[])).toEqual(sorted(PORTABLE_BOARD_REQUIRED));
    expect(names(schema['properties'])).toEqual(sorted(PORTABLE_BOARD_REQUIRED));
    const item = obj(defs['item']);
    expect(sorted(item['required'] as string[])).toEqual(sorted(PORTABLE_ITEM_REQUIRED));
    expect(names(item['properties'])).toEqual(
      sorted([...PORTABLE_ITEM_REQUIRED, ...PORTABLE_ITEM_OPTIONAL]),
    );
    expect(obj(obj(item['properties'])['t'])['enum']).toEqual([...ITEM_TYPES]);
    const [attached, free] = obj(defs['endpoint'])['anyOf'] as Json[];
    expect(sorted(obj(attached)['required'] as string[])).toEqual(
      sorted(PORTABLE_ENDPOINT_ATTACHED_REQUIRED),
    );
    expect(names(obj(attached)['properties'])).toEqual(
      sorted([...PORTABLE_ENDPOINT_ATTACHED_REQUIRED, ...PORTABLE_ENDPOINT_ATTACHED_OPTIONAL]),
    );
    expect(sorted(obj(free)['required'] as string[])).toEqual(
      sorted(PORTABLE_ENDPOINT_FREE_REQUIRED),
    );
    expect(names(obj(free)['properties'])).toEqual(
      sorted([...PORTABLE_ENDPOINT_FREE_REQUIRED, ...PORTABLE_ENDPOINT_FREE_OPTIONAL]),
    );
  });

  it.each(['all-item-types', 'frame-with-children', 'connectors', 'rich-text', 'presentation'])(
    'validates the fixture %s, like the validator',
    (name) => {
      const json = load(new URL(`../../fixtures/portable/${name}.json`, import.meta.url));
      expect(check(schema, json)).toBe(true);
      expect(validatePortableBoard(json).ok).toBe(true);
    },
  );

  it('agrees with the validator on invalid documents', () => {
    const base = {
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
    };
    const wrap = (...items: unknown[]): unknown => ({ format: 'harness-board', version: 1, items });
    const bad: unknown[] = [
      null,
      [],
      { format: 'harness-board', version: 1 },
      { format: 'harness-board', version: 2, items: [] },
      { format: 'other', version: 1, items: [] },
      wrap('x'),
      wrap({ ...base, t: 'blob' }),
      wrap({ ...base, id: 'bad id' }),
      wrap({ ...base, id: '' }),
      wrap({ ...base, id: 'x'.repeat(65) }),
      wrap({ ...base, w: -1 }),
      wrap({ ...base, x: 'a' }),
      wrap({ ...base, text: 1 }),
      wrap({ ...base, s: [] }),
      wrap({ ...base, lock: 'yes' }),
      wrap({ ...base, z: '' }),
      wrap({ ...base, z: null }),
      wrap({ ...base, p: 3 }),
      wrap({ ...base, pr: 3 }),
      wrap({ ...base, c: { lb: 3 } }),
      wrap({ ...base, c: { a: { i: 3 } } }),
      wrap({ ...base, c: { a: { x: 1 } } }),
      wrap({ ...base, c: { a: { i: 'abcdefghijkl', s: 'x' } } }),
      wrap({ ...base, c: { a: { i: 'abcdefghijkl', o: 2 } } }),
      wrap({ ...base, c: { a: { i: 'abcdefghijkl', pt: [1] } } }),
      wrap({ ...base, c: { b: { x: 1, y: 2, was: { s: 'r' } } } }),
    ];
    for (const doc of bad) {
      expect(validatePortableBoard(doc).ok, JSON.stringify(doc)).toBe(false);
      expect(check(schema, doc), JSON.stringify(doc)).toBe(false);
    }
    const good: unknown[] = [
      wrap(base),
      wrap({ ...base, c: { lb: 'a **b**' } }),
      wrap({ ...base, p: null, pr: null, lock: false, z: 'a0', extra: { any: 1 } }),
      wrap({
        ...base,
        id: 'tmp-1',
        c: { a: { x: 1, y: 2 }, b: { i: 'tmp-2', s: 'auto', o: 0.5, pt: [1, 2] } },
      }),
      wrap({ ...base, c: { b: { x: 1, y: 2, was: { i: 'abcdefghijkl', s: 'r', o: 0 } } } }),
    ];
    for (const doc of good) {
      expect(validatePortableBoard(doc).ok, JSON.stringify(doc)).toBe(true);
      expect(check(schema, doc), JSON.stringify(doc)).toBe(true);
    }
  });
});

describe('format tags (ADR-0113)', () => {
  it('the validator reads the old and the new tag and refuses others', () => {
    const doc = (format: string): unknown => ({ format, version: 1, items: [] });
    expect(validatePortableBoard(doc('harness-board')).ok).toBe(true);
    expect(validatePortableBoard(doc('workplace-board')).ok).toBe(true);
    expect(validatePortableBoard(doc('other-board')).ok).toBe(false);
  });
});
