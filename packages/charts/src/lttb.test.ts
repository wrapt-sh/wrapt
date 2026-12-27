import { describe, expect, it } from 'vitest';
import { lttb, maxPointsFor } from './lttb';

const wave = (n: number) => Array.from({ length: n }, (_, x) => ({ x, y: Math.sin(x / 7) * 100 }));

describe('lttb', () => {
  it('reduces to the target and keeps both endpoints', () => {
    const data = wave(1000);
    const out = lttb(data, 100);
    expect(out).toHaveLength(100);
    expect(out[0]).toBe(data[0]);
    expect(out[out.length - 1]).toBe(data[999]);
  });

  it('keeps the points in order and from the input', () => {
    const data = wave(500);
    const out = lttb(data, 50);
    for (let i = 1; i < out.length; i += 1)
      expect((out[i] as { x: number }).x).toBeGreaterThan((out[i - 1] as { x: number }).x);
    for (const p of out) expect(data).toContain(p);
  });

  it('keeps a spike that a stride sample would miss', () => {
    const data = wave(1000).map((p) => ({ ...p, y: 0 }));
    data[503] = { x: 503, y: 500 };
    expect(lttb(data, 60)).toContain(data[503]);
  });

  it('passes a short series, or a target under 3, through', () => {
    const data = wave(10);
    expect(lttb(data, 10)).toEqual(data);
    expect(lttb(data, 50)).toEqual(data);
    expect(lttb(data, 2)).toEqual(data);
    expect(lttb([], 5)).toEqual([]);
  });
});

describe('lttb (kit)', () => {
  it('returns exactly the threshold, keeping the first and last point', () => {
    const data = Array.from({ length: 1000 }, (_, i) => ({ x: i, y: Math.sin(i / 20) * 10 }));
    const out = lttb(data, 100);
    expect(out).toHaveLength(100);
    expect(out[0]).toBe(data[0]);
    expect(out[99]).toBe(data[999]);
  });

  it('keeps x ascending and only points that exist in the input', () => {
    const data = Array.from({ length: 1000 }, (_, i) => ({ x: i, y: Math.sin(i / 20) * 10 }));
    const out = lttb(data, 60);
    for (let i = 1; i < out.length; i++)
      expect((out[i] as { x: number }).x).toBeGreaterThan((out[i - 1] as { x: number }).x);
    for (const p of out) expect(data).toContain(p);
  });

  it('keeps a spike that a stride sample would drop', () => {
    const data = Array.from({ length: 1000 }, (_, i) => ({ x: i, y: i === 503 ? 1000 : 1 }));
    expect(lttb(data, 50).some((p) => p.y === 1000)).toBe(true);
  });

  it('allows about two points per pixel', () => {
    expect(maxPointsFor(600)).toBe(1200);
    expect(maxPointsFor(1)).toBe(3);
  });
});
