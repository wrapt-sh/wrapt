import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { formatRef, formatTextRef, parseRef, parseTextRef } from './grammar.ts';
import {
  compareExport,
  exportShapeProblem,
  isRecord,
  mapErrorName,
  regexProblems,
  supplementProblems,
  type Supplement,
  type GrammarExport,
} from './vectors-check.ts';
import vectors from './vectors.json' with { type: 'json' };

/** The Rust export is the authority (ADR-0008). Read at run time so tsc and dependency-cruiser do not see it. */
const EXPORT_PATH = resolve(
  import.meta.dirname,
  '../../../../crates/platform/core/testdata/refs-grammar.json',
);
const raw: unknown = JSON.parse(readFileSync(EXPORT_PATH, 'utf8'));
const shape = exportShapeProblem(raw);
const grammar = raw as GrammarExport;

const ERROR_KINDS = [
  'empty',
  'syntax',
  'prefix',
  'number',
  'child',
  'time',
  'fragment',
  'namespace',
  'external_id',
  'trailing',
  'text',
];

describe('Rust export (refs-grammar.json)', () => {
  it('is well formed', () => {
    expect(shape).toBeNull();
  });

  it('is rejected when malformed (self-test)', () => {
    const copy = structuredClone(grammar);
    expect(exportShapeProblem(copy)).toBeNull();
    expect(exportShapeProblem({ ...copy, version: 2 })).not.toBeNull();
    expect(
      exportShapeProblem({ ...copy, regex: { ...copy.regex, text_ref: undefined } }),
    ).not.toBeNull();
    expect(exportShapeProblem({ ...copy, extract: [] })).not.toBeNull();
    const unknown = structuredClone(grammar);
    unknown.parse.push({ input: 'x', ok: false, error: 'Bogus' });
    expect(exportShapeProblem(unknown)).toMatch(/unknown Rust error name/);
    const noOk = structuredClone(grammar) as unknown as { parse: Record<string, unknown>[] };
    const first = noOk.parse[0];
    if (first) delete first['ok'];
    expect(exportShapeProblem(noOk)).toMatch(/without ok/);
    expect(mapErrorName('ExternalId')).toBe('external_id');
    expect(mapErrorName('toString')).toBeNull();
  });

  it('agrees with the TypeScript parser on every parse and text case', () => {
    expect(compareExport(grammar)).toEqual([]);
  });

  it('fails when one expected canonical changes (self-test)', () => {
    const copy = structuredClone(grammar);
    const valid = copy.parse.find((c) => c.ok);
    if (valid) valid.canonical = `${valid.canonical ?? ''}x`;
    expect(compareExport(copy)).not.toEqual([]);
    const bad = structuredClone(grammar);
    const invalid = bad.parse.find((c) => !c.ok);
    if (invalid) invalid.error = invalid.error === 'Empty' ? 'Syntax' : 'Empty';
    expect(compareExport(bad)).not.toEqual([]);
  });

  it('has regexes that compile and match what the parser accepts', () => {
    expect(regexProblems(grammar)).toEqual([]);
  });

  it('covers every shape of value', () => {
    const parts = grammar.parse.flatMap((c) => (c.ok && c.parts ? [c.parts] : []));
    expect(parts.some((p) => 'external' in p)).toBe(true);
    expect(parts.some((p) => 'child' in p)).toBe(true);
    expect(parts.some((p) => 'anchor' in p && 'time' in (p['anchor'] as object))).toBe(true);
    expect(parts.some((p) => 'anchor' in p && 'fragment' in (p['anchor'] as object))).toBe(true);
    expect(grammar.text.some((c) => c.ok && c.label !== undefined)).toBe(true);
  });
});

describe('vectors.json is a supplement to the export', () => {
  it('shares no input with the export unless it adds a field, and then agrees', () => {
    expect(supplementProblems(vectors, grammar)).toEqual([]);
  });

  it('detects a duplicate and a disagreement (self-test)', () => {
    const exported = grammar.parse.find((c) => !c.ok);
    if (!exported) throw new Error('export has no invalid case');
    const kind = mapErrorName(exported.error) ?? 'empty';
    const other = kind === 'empty' ? 'syntax' : 'empty';
    const make = (invalid: { input: string; error: string; offset?: number }[]): Supplement => ({
      format: 1,
      source: 'self-test',
      refs: { valid: [], invalid },
      text_refs: { valid: [], invalid: [] },
    });
    const input = exported.input;
    expect(
      supplementProblems(make([{ input: 'only-in-supplement', error: kind }]), grammar),
    ).toEqual([]);
    expect(supplementProblems(make([{ input, error: kind }]), grammar).join()).toMatch(/duplicate/);
    expect(supplementProblems(make([{ input, error: other, offset: 1 }]), grammar).join()).toMatch(
      /disagrees/,
    );
    expect(supplementProblems(make([{ input, error: kind, offset: 1 }]), grammar)).toEqual([]);
  });
});

/** Returns a description of the first shape problem, or null. A malformed replacement file must fail loudly. */
function shapeProblem(file: unknown): string | null {
  if (!isRecord(file)) return 'file is not an object';
  if (file['format'] !== 1) return 'format must be 1';
  if (typeof file['source'] !== 'string' || file['source'].length === 0) return 'source missing';
  const refs = file['refs'];
  const texts = file['text_refs'];
  if (!isRecord(refs) || !isRecord(texts)) return 'refs and text_refs must be objects';
  const lists: [string, unknown, (c: Record<string, unknown>) => string | null][] = [
    ['refs.valid', refs['valid'], (c) => (typeof c['canonical'] === 'string' ? null : 'canonical')],
    ['refs.invalid', refs['invalid'], (c) => errorProblem(c)],
    ['text_refs.valid', texts['valid'], (c) => (typeof c['ref'] === 'string' ? null : 'ref')],
    ['text_refs.invalid', texts['invalid'], (c) => errorProblem(c)],
  ];
  for (const [name, list, check] of lists) {
    if (!Array.isArray(list) || list.length === 0) return `${name} must be a non-empty array`;
    for (const c of list as unknown[]) {
      if (!isRecord(c) || typeof c['input'] !== 'string') return `${name}: case without input`;
      const problem = check(c);
      if (problem) return `${name}: ${problem} (${JSON.stringify(c['input'])})`;
    }
  }
  return null;
}

function errorProblem(c: Record<string, unknown>): string | null {
  if (typeof c['error'] !== 'string' || !ERROR_KINDS.includes(c['error']))
    return 'unknown error kind';
  if (c['offset'] !== undefined && typeof c['offset'] !== 'number')
    return 'offset must be a number';
  return null;
}

describe('vectors.json shape', () => {
  it('is well formed', () => {
    expect(shapeProblem(vectors)).toBeNull();
  });

  it('rejects malformed files', () => {
    expect(shapeProblem(null)).not.toBeNull();
    expect(shapeProblem({ ...vectors, format: 2 })).not.toBeNull();
    expect(shapeProblem({ ...vectors, refs: { valid: [], invalid: [] } })).not.toBeNull();
    expect(
      shapeProblem({
        ...vectors,
        refs: { ...vectors.refs, invalid: [{ input: 'x', error: 'nope' }] },
      }),
    ).not.toBeNull();
  });

  it('is non-empty in every list', () => {
    expect(vectors.refs.valid.length).toBeGreaterThan(0);
    expect(vectors.text_refs.invalid.length).toBeGreaterThan(0);
  });
});

describe('refs: valid', () => {
  it.each(vectors.refs.valid.map((c) => [c.input, c] as const))('%s', (_name, c) => {
    const r = parseRef(c.input);
    if (!r.ok) throw new Error(`should parse: ${JSON.stringify(r)}`);
    expect(formatRef(r.value)).toBe(c.canonical);
    if ('parsed' in c) expect(r.value).toEqual(c.parsed);
    const back = parseRef(c.canonical);
    if (!back.ok) throw new Error('canonical form should parse');
    expect(back.value).toEqual(r.value);
  });
});

describe('refs: invalid', () => {
  it.each(vectors.refs.invalid.map((c) => [c.input, c] as const))('%s', (_name, c) => {
    const r = parseRef(c.input);
    expect(r.ok).toBe(false);
    if (r.ok) return;
    expect(r.error).toBe(c.error);
    expect(r.offset).toBe('offset' in c ? c.offset : undefined);
  });
});

describe('text refs: valid', () => {
  it.each(vectors.text_refs.valid.map((c) => [c.input, c] as const))('%s', (_name, c) => {
    const t = parseTextRef(c.input);
    if (!t.ok) throw new Error(`should parse: ${JSON.stringify(t)}`);
    expect(formatRef(t.value.ref)).toBe(c.ref);
    expect(t.value.label).toBe('label' in c ? c.label : undefined);
    const back = parseTextRef(formatTextRef(t.value));
    if (!back.ok) throw new Error('formatted text ref should parse');
    expect(back.value).toEqual(t.value);
  });
});

describe('text refs: invalid', () => {
  it.each(vectors.text_refs.invalid.map((c) => [c.input, c] as const))('%s', (_name, c) => {
    const t = parseTextRef(c.input);
    expect(t.ok).toBe(false);
    if (!t.ok) expect(t.error).toBe(c.error);
  });
});
