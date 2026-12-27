import { describe, expect, it } from 'vitest';
import { validateItem } from './validate.ts';

const good = {
  id: 'k3f9Xa2LmQ7p',
  t: 'sticky',
  g: [10, 20, 100, 80, 0, null],
  z: 'a0',
  s: { fill: 'yellow' },
  d: {},
};

describe('validateItem', () => {
  it('accepts a well-formed item and unknown keys', () => {
    expect(validateItem(good)).toEqual({ ok: true, errors: [] });
    expect(
      validateItem({
        ...good,
        future: { anything: 1 },
        p2: 'x',
        g: [0, 0, 0, 0, -45, 'frame0000001'],
      }).ok,
    ).toBe(true);
    expect(validateItem({ ...good, lock: true, pr: 'a1', c: { a: { x: 1, y: 2 } } }).ok).toBe(true);
  });

  it('rejects a non-object', () => {
    expect(validateItem(null).ok).toBe(false);
    expect(validateItem([]).ok).toBe(false);
    expect(validateItem('x').ok).toBe(false);
  });

  it('rejects bad ids and types', () => {
    expect(validateItem({ ...good, id: 'short' }).ok).toBe(false);
    expect(validateItem({ ...good, id: undefined }).ok).toBe(false);
    expect(validateItem({ ...good, t: 'blob' }).ok).toBe(false);
    expect(validateItem({ ...good, t: 'ref_card' }).ok).toBe(true);
  });

  it('rejects malformed geometry', () => {
    for (const g of [
      undefined,
      [],
      [0, 0, 1, 1, 0],
      [0, 0, 1, 1, 0, null, 7],
      [0, 0, -1, 1, 0, null],
      [0, 0, 1, -0.5, 0, null],
      [Number.NaN, 0, 1, 1, 0, null],
      [0, Number.POSITIVE_INFINITY, 1, 1, 0, null],
      ['0', 0, 1, 1, 0, null],
      [0, 0, 1, 1, 0, 5],
      [0, 0, 1, 1, 0, undefined],
    ]) {
      expect(validateItem({ ...good, g }).ok).toBe(false);
    }
  });

  it('accepts zero width and height', () => {
    expect(validateItem({ ...good, g: [0, 0, 0, 0, 0, null] }).ok).toBe(true);
  });

  it('rejects bad rank, style, data and flags', () => {
    expect(validateItem({ ...good, z: '' }).ok).toBe(false);
    expect(validateItem({ ...good, z: 5 }).ok).toBe(false);
    expect(validateItem({ ...good, s: [] }).ok).toBe(false);
    expect(validateItem({ ...good, d: 'x' }).ok).toBe(false);
    expect(validateItem({ ...good, lock: 'yes' }).ok).toBe(false);
    expect(validateItem({ ...good, pr: 3 }).ok).toBe(false);
  });

  it('reports every error', () => {
    const result = validateItem({ id: 'x', t: 'blob', g: 1, z: '' });
    expect(result.ok).toBe(false);
    expect(result.errors.length).toBeGreaterThanOrEqual(4);
  });
});
