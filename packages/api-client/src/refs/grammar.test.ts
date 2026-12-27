import { describe, expect, it } from 'vitest';
import {
  formatRef,
  formatTextRef,
  parseRef,
  parseTextRef,
  refIdentity,
  type Ref,
} from './grammar.ts';

/** mulberry32: a small seeded generator, so a failure is reproducible. */
function rng(seed: number): () => number {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function generator(seed: number) {
  const next = rng(seed);
  const int = (min: number, max: number) => min + Math.floor(next() * (max - min + 1));
  const pick = (alphabet: string, min: number, max: number) =>
    Array.from({ length: int(min, max) }, () => alphabet[int(0, alphabet.length - 1)]).join('');
  const upper = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ';
  const lower = 'abcdefghijklmnopqrstuvwxyz';
  const digits = '0123456789';
  const number = () =>
    next() < 0.1 ? 999_999_999_999 : int(1, next() < 0.5 ? 999 : 999_999_999_999);
  const ref = (): Ref => {
    if (next() < 0.25) {
      return {
        type: 'external',
        namespace: pick(lower, 1, 1) + pick(lower + digits + '_', 0, 20),
        id: pick(upper + lower + digits + '_.:-', 1, 200),
      };
    }
    const r: Ref = { type: 'key', prefix: pick(upper, 1, 4), number: number() };
    if (next() < 0.4) {
      r.child = { kind: pick(lower, 1, 1) + pick(lower + digits, 0, 31), number: number() };
    }
    const a = next();
    if (a < 0.3)
      r.anchor = { type: 'time', seconds: next() < 0.2 ? 4_294_967_295 : int(0, 4_294_967_295) };
    else if (a < 0.5)
      r.anchor = { type: 'fragment', fragment: pick(upper + lower + digits + '_-', 1, 64) };
    return r;
  };
  const text = (alphabet: string, max: number) => pick(alphabet, 0, max);
  return { ref, text, int };
}

const NOISE = 'TLMN-:/@#|[]s0123456789 .e\u0301\u0085\ufeff\u00e9\ud83d\ude00\u200d';

function chars(s: string): string[] {
  return Array.from(s);
}

/** Seeded fuzz loops; the explicit timeout keeps them green on a heavily loaded CI machine. */
const FUZZ_ITERATIONS = 2_000;
const FUZZ_TIMEOUT_MS = 30_000;

describe('round trip', () => {
  it('parse(format(r)) is the identity for generated refs', () => {
    const g = generator(0xc0ffee);
    for (let i = 0; i < 500; i++) {
      const r = g.ref();
      const s = formatRef(r);
      const parsed = parseRef(s);
      if (!parsed.ok) throw new Error(`${s}: ${parsed.error}`);
      expect(parsed.value).toEqual(r);
    }
  });

  it('time anchors round trip across the full range', () => {
    for (const seconds of [0, 1, 59, 60, 3599, 3600, 3661, 359_999, 360_000, 4_294_967_295]) {
      const r: Ref = { type: 'key', prefix: 'M', number: 1, anchor: { type: 'time', seconds } };
      const parsed = parseRef(formatRef(r));
      expect(parsed).toEqual({ ok: true, value: r });
      expect(parseRef(`M-1@${String(seconds)}s`)).toEqual({ ok: true, value: r });
    }
  });

  it(
    'format(parse(s)) is idempotent',
    () => {
      const g = generator(7);
      const alphabet = chars('TLMNtlmn-:/@#|0123456789sS._ ');
      let accepted = 0;
      for (let i = 0; i < FUZZ_ITERATIONS; i++) {
        const s = Array.from(
          { length: g.int(0, 14) },
          () => alphabet[g.int(0, alphabet.length - 1)],
        ).join('');
        const once = parseRef(s);
        if (!once.ok) continue;
        accepted++;
        const text = formatRef(once.value);
        const twice = parseRef(text);
        if (!twice.ok) throw new Error(`${s} -> ${text} does not parse`);
        expect(formatRef(twice.value)).toBe(text);
      }
      expect(accepted).toBeGreaterThan(0);
    },
    FUZZ_TIMEOUT_MS,
  );

  it('text refs round trip', () => {
    const g = generator(11);
    for (let i = 0; i < 200; i++) {
      const ref = g.ref();
      const label = i % 3 === 0 ? undefined : `w${g.text('abc xyz|é😀', 40)}z`;
      const t = label === undefined ? { ref } : { ref, label };
      const parsed = parseTextRef(formatTextRef(t));
      expect(parsed).toEqual({ ok: true, value: t });
    }
  });
});

describe('robustness', () => {
  it(
    'never throws on random strings',
    () => {
      const g = generator(99);
      const alphabet = chars(NOISE);
      for (let i = 0; i < FUZZ_ITERATIONS; i++) {
        const s = Array.from(
          { length: g.int(0, 40) },
          () => alphabet[g.int(0, alphabet.length - 1)],
        ).join('');
        const r = parseRef(s);
        expect(typeof r.ok).toBe('boolean');
        const t = parseTextRef(s);
        expect(typeof t.ok).toBe('boolean');
        const wrapped = parseTextRef(`[[${s}]]`);
        expect(typeof wrapped.ok).toBe('boolean');
      }
    },
    FUZZ_TIMEOUT_MS,
  );

  it('never throws on lone surrogates and huge inputs', () => {
    for (const s of [
      '\ud800',
      'T-\udc00',
      '[[T-1|\ud800]]',
      'x'.repeat(100_000),
      'T-' + '9'.repeat(100_000),
    ]) {
      expect(() => parseRef(s)).not.toThrow();
      expect(() => parseTextRef(s)).not.toThrow();
    }
  });

  it('maps case for ASCII only', () => {
    // U+017F (long s) upper-cases to "S" and U+212A (Kelvin) lower-cases to "k" in JavaScript; Rust leaves both alone.
    expect(parseRef('\u017f-1')).toMatchObject({ ok: false, error: 'syntax' });
    expect(parseRef('\u212a:abc')).toMatchObject({ ok: false, error: 'syntax' });
    expect(parseRef('x:\u212a')).toMatchObject({ ok: false, error: 'external_id' });
  });
});

describe('refIdentity', () => {
  it.each([
    ['M-41@01:40', 'M-41'],
    ['m-41@100s', 'M-41'],
    ['N-4#b7f3', 'N-4'],
    ['L-3/run-42@00:05', 'L-3/run-42'],
    ['T-205', 'T-205'],
    ['stripe:acme:cus_123', 'stripe:acme:cus_123'],
  ])('%s -> %s', (input, identity) => {
    const r = parseRef(input);
    if (!r.ok) throw new Error('should parse');
    expect(refIdentity(r.value)).toBe(identity);
  });
});

describe('labels', () => {
  it('counts code points, not UTF-16 units', () => {
    expect(parseTextRef(`[[T-1|${'\u{1F600}'.repeat(200)}]]`).ok).toBe(true);
    expect(parseTextRef(`[[T-1|${'\u{1F600}'.repeat(201)}]]`)).toMatchObject({
      ok: false,
      error: 'text',
    });
  });

  it('trims the Unicode White_Space set: NEL yes, BOM no', () => {
    expect(parseTextRef('[[T-1|\u0085]]')).toMatchObject({ ok: false, error: 'text' });
    expect(parseTextRef('[[T-1|\ufeffx]]')).toEqual({
      ok: true,
      value: { ref: { type: 'key', prefix: 'T', number: 1 }, label: '\ufeffx' },
    });
    expect(parseTextRef('[[T-1|\u180ex\u200b]]')).toMatchObject({
      ok: true,
      value: { label: '\u180ex\u200b' },
    });
  });
});
