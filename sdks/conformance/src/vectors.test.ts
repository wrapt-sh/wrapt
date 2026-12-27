import { describe, expect, it } from 'vitest';
import {
  expandRepeats,
  loadServerVectors,
  loadWebVectors,
  validateServerVector,
  validateWebVector,
} from './vectors.ts';

describe('vector loading', () => {
  it('every server vector file validates', () => {
    const vs = loadServerVectors();
    expect(vs.length).toBeGreaterThanOrEqual(10);
    for (const v of vs) {
      expect(v.targets.length).toBeGreaterThan(0);
      expect(v.calls.length).toBeGreaterThan(0);
    }
    expect(new Set(vs.map((v) => v.name)).size).toBe(vs.length);
  });

  it('every web vector file validates', () => {
    const vs = loadWebVectors();
    expect(vs.length).toBeGreaterThanOrEqual(3);
    for (const v of vs) expect(v.targets).toContain('web');
  });

  it('filters server vectors by target', () => {
    const go = loadServerVectors('go');
    expect(go.length).toBeGreaterThan(0);
    for (const v of go) expect(v.targets).toContain('go');
  });
});

describe('validation', () => {
  const ok = {
    name: 'x',
    targets: ['core'],
    config: { writeKey: 'k' },
    calls: [{ method: 'track', args: { userId: 'u', event: 'e' } }],
    expect: { messages: [] },
  };
  it('accepts a minimal vector', () => {
    expect(() => validateServerVector(ok, 'x.json')).not.toThrow();
  });
  it.each([
    ['missing name', { ...ok, name: undefined }, /name/],
    ['unknown target', { ...ok, targets: ['ruby'] }, /targets/],
    ['empty targets', { ...ok, targets: [] }, /targets/],
    ['bad method', { ...ok, calls: [{ method: 'flush', args: {} }] }, /method/],
    ['array args', { ...ok, calls: [{ method: 'track', args: [] }] }, /args/],
    ['missing messages', { ...ok, expect: {} }, /messages/],
    ['no writeKey', { ...ok, config: {} }, /writeKey/],
    ['bad dropped', { ...ok, expect: { messages: [], dropped: -1 } }, /dropped/],
  ])('rejects %s', (_label, v, re) => {
    expect(() => validateServerVector(v, 'x.json')).toThrow(re);
  });

  it('validates web vectors', () => {
    const w = {
      name: 'w',
      targets: ['web'],
      policy: { mode: 'full', version: 1 },
      calls: [{ method: 'track', args: ['e', { a: 1 }] }],
      expect: { messages: [] },
    };
    expect(() => validateWebVector(w, 'w.json')).not.toThrow();
    expect(() => validateWebVector({ ...w, policy: { mode: 'x', version: 1 } }, 'w.json')).toThrow(
      /policy/,
    );
    expect(() =>
      validateWebVector({ ...w, calls: [{ method: 'nope', args: [] }] }, 'w.json'),
    ).toThrow(/method/);
    expect(() =>
      validateWebVector({ ...w, calls: [{ method: 'track', args: {} }] }, 'w.json'),
    ).toThrow(/args/);
    expect(() =>
      validateWebVector({ ...w, expect: { messages: [], match: 'fuzzy' } }, 'w.json'),
    ).toThrow(/match/);
  });
});

describe('expandRepeats', () => {
  it('expands $repeat strings anywhere in the value', () => {
    expect(expandRepeats({ a: { $repeat: ['ab', 3] }, b: [{ $repeat: ['é', 2] }] })).toEqual({
      a: 'ababab',
      b: ['éé'],
    });
  });
  it('leaves other values untouched', () => {
    expect(expandRepeats({ a: 1, b: 'x', c: null })).toEqual({ a: 1, b: 'x', c: null });
  });
});
