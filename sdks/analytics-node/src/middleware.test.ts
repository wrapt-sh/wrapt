import { describe, expect, it, vi } from 'vitest';
import { anonymousIdFromCookieHeader, hxExpress, hxFastify } from './middleware.ts';

const ID = '0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b';

describe('anonymousIdFromCookieHeader', () => {
  it('reads a valid _hx_id among other cookies', () => {
    expect(anonymousIdFromCookieHeader(`a=1; _hx_id=${ID}; b=2`)).toBe(ID);
    expect(anonymousIdFromCookieHeader(`_hx_id=${ID}`)).toBe(ID);
  });
  it('ignores values that are not UUIDs', () => {
    expect(anonymousIdFromCookieHeader('_hx_id=not-a-uuid')).toBeUndefined();
    expect(anonymousIdFromCookieHeader('_hx_id=')).toBeUndefined();
    expect(anonymousIdFromCookieHeader(`_hx_id=${ID}x`)).toBeUndefined();
    expect(anonymousIdFromCookieHeader(`_hx_id=%E0%A4%A`)).toBeUndefined();
  });
  it('ignores an absent header or cookie, and look-alike names', () => {
    expect(anonymousIdFromCookieHeader(undefined)).toBeUndefined();
    expect(anonymousIdFromCookieHeader('')).toBeUndefined();
    expect(anonymousIdFromCookieHeader('a=1')).toBeUndefined();
    expect(anonymousIdFromCookieHeader(`x_hx_id=${ID}`)).toBeUndefined();
    expect(anonymousIdFromCookieHeader(`_hx_id2=${ID}`)).toBeUndefined();
  });
  it('accepts a header given as a list', () => {
    expect(anonymousIdFromCookieHeader(['a=1', `_hx_id=${ID}`])).toBe(ID);
  });
  it('decodes a percent-encoded value', () => {
    expect(anonymousIdFromCookieHeader(`_hx_id=${encodeURIComponent(ID)}`)).toBe(ID);
  });
});

describe('hxExpress', () => {
  it('sets req.hx.anonymousId and calls next without touching the response', () => {
    const req: { headers: { cookie?: string }; hx?: { anonymousId?: string } } = {
      headers: { cookie: `_hx_id=${ID}` },
    };
    const res = { setHeader: vi.fn(), cookie: vi.fn() };
    const next = vi.fn();
    hxExpress()(req, res, next);
    expect(req.hx).toEqual({ anonymousId: ID });
    expect(next).toHaveBeenCalledTimes(1);
    expect(res.setHeader).not.toHaveBeenCalled();
    expect(res.cookie).not.toHaveBeenCalled();
  });
  it('sets an empty hx when the cookie is invalid or absent', () => {
    for (const cookie of ['_hx_id=zzz', undefined]) {
      const req: { headers: { cookie?: string }; hx?: { anonymousId?: string } } = {
        headers: cookie === undefined ? {} : { cookie },
      };
      const next = vi.fn();
      hxExpress()(req, {}, next);
      expect(req.hx).toEqual({});
      expect(next).toHaveBeenCalledTimes(1);
    }
  });
});

describe('hxFastify', () => {
  it('sets request.hx in an onRequest hook and calls done', () => {
    const request: { headers: { cookie?: string }; hx?: { anonymousId?: string } } = {
      headers: { cookie: `a=b; _hx_id=${ID}` },
    };
    const done = vi.fn();
    hxFastify(request, {}, done);
    expect(request.hx).toEqual({ anonymousId: ID });
    expect(done).toHaveBeenCalledTimes(1);
  });
  it('ignores an invalid cookie', () => {
    const request: { headers: { cookie?: string }; hx?: { anonymousId?: string } } = {
      headers: { cookie: '_hx_id=bad' },
    };
    hxFastify(request, {}, () => undefined);
    expect(request.hx).toEqual({});
  });
});
