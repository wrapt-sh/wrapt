import { describe, expect, it } from 'vitest';
import { parseRef } from './grammar.ts';
import { refUrl } from './url.ts';
import vectors from './vectors.json' with { type: 'json' };

const BASE = 'https://wrapt.example';

describe('refUrl: valid refs', () => {
  it.each([
    ['t-205', '/r/T-205'],
    ['L-3/run-42', '/r/L-3/run-42'],
    ['M-41@100s', '/r/M-41@01:40'],
    ['M-41@3600s', '/r/M-41@01:00:00'],
    ['M-41#u-311', '/r/M-41#u-311'],
    ['stripe:acme:cus_123', '/r/stripe:acme:cus_123'],
    ['STRIPE:Quince:CUS_123', '/r/stripe:Quince:CUS_123'],
    ['L-3/run-42@00:05', '/r/L-3/run-42@00:05'],
  ])('%s -> %s', (input, url) => {
    expect(refUrl(input)).toBe(url);
  });

  it('accepts a parsed ref', () => {
    const r = parseRef('m-41@100s');
    if (!r.ok) throw new Error('should parse');
    expect(refUrl(r.value)).toBe('/r/M-41@01:40');
  });

  it('adds t as a query parameter, before a fragment hash', () => {
    expect(refUrl('M-41', { t: 754 })).toBe('/r/M-41?t=754');
    expect(refUrl('M-41', { t: 0 })).toBe('/r/M-41?t=0');
    expect(refUrl('M-41#u-311', { t: 5 })).toBe('/r/M-41?t=5#u-311');
  });

  it.each([-1, 1.5, Number.NaN, Number.POSITIVE_INFINITY, Number.MAX_SAFE_INTEGER + 1])(
    'drops t = %s',
    (t) => {
      expect(refUrl('M-41', { t })).toBe('/r/M-41');
    },
  );

  it('makes the URL absolute with an origin, with or without a trailing slash', () => {
    expect(refUrl('T-205', { origin: 'https://wrapt.example' })).toBe(
      'https://wrapt.example/r/T-205',
    );
    expect(refUrl('T-205', { origin: 'https://wrapt.example/' })).toBe(
      'https://wrapt.example/r/T-205',
    );
    expect(refUrl('M-41', { origin: 'https://wrapt.example', t: 9 })).toBe(
      'https://wrapt.example/r/M-41?t=9',
    );
  });
});

describe('refUrl: input that does not parse', () => {
  it.each([
    ['nope', '/r/nope'],
    ['T-0', '/r/T-0'],
    [' T-1', '/r/%20T-1'],
    ['a/b', '/r/a%2Fb'],
    ['T-1?x=1#y', '/r/T-1%3Fx%3D1%23y'],
    ['T-1\\..', '/r/T-1%5C..'],
    ['é', '/r/%C3%A9'],
    ['\u{1F600}', '/r/%F0%9F%98%80'],
  ])('%s is one percent-encoded segment', (input, url) => {
    expect(refUrl(input)).toBe(url);
  });

  it.each(['', '.', '..', '%2e', '%2E%2e', '%2e%2E', '.%2e', '%2e.'])(
    'dot segment or empty %j becomes /r/-',
    (input) => {
      expect(refUrl(input)).toBe('/r/-');
      expect(new URL(refUrl(input), BASE).pathname).toBe('/r/-');
    },
  );

  it('keeps t and origin', () => {
    expect(refUrl('nope', { t: 3, origin: BASE })).toBe(`${BASE}/r/nope?t=3`);
    expect(refUrl('..', { origin: BASE })).toBe(`${BASE}/r/-`);
  });

  it('never throws, even on lone surrogates and malformed objects', () => {
    expect(refUrl('\ud800')).toBe('/r/-');
    expect(refUrl('T-\udc00')).toBe('/r/-');
    expect(() => refUrl(null as never)).not.toThrow();
    expect(refUrl(null as never)).toBe('/r/-');
    expect(() => refUrl({ type: 'key' } as never)).not.toThrow();
    expect(refUrl({ type: 'key', prefix: '..', number: 1 } as never)).not.toBe('');
  });
});

describe('refUrl: every vector input', () => {
  const inputs = [
    ...vectors.refs.valid.map((c) => c.input),
    ...vectors.refs.invalid.map((c) => c.input),
    ...vectors.text_refs.valid.map((c) => c.input),
    ...vectors.text_refs.invalid.map((c) => c.input),
  ];

  it('parses back to a /r/ path on the same origin, with no query or hash from user text', () => {
    for (const input of inputs) {
      const url = new URL(refUrl(input), BASE);
      expect(url.origin, JSON.stringify(input)).toBe(BASE);
      expect(url.pathname.startsWith('/r/'), JSON.stringify(input)).toBe(true);
      expect(
        url.pathname
          .split('/')
          .slice(2)
          .every((s) => s !== '.' && s !== '..' && s !== ''),
        JSON.stringify(input),
      ).toBe(true);
    }
  });

  it('valid inputs give their canonical form in the path', () => {
    for (const c of vectors.refs.valid) {
      const url = new URL(refUrl(c.input), BASE);
      const [path = '', hash = ''] = c.canonical.split('#');
      expect(decodeURIComponent(url.pathname)).toBe(`/r/${path}`);
      expect(url.hash).toBe(hash === '' ? '' : `#${hash}`);
    }
  });

  it('invalid inputs stay on one path segment', () => {
    for (const c of vectors.refs.invalid) {
      const url = new URL(refUrl(c.input), BASE);
      expect(url.search).toBe('');
      expect(url.hash).toBe('');
      expect(url.pathname.split('/').length, JSON.stringify(c.input)).toBe(3);
    }
  });
});
