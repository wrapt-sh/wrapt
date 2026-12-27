/** Express/Connect middleware for the server-render visitor helper (structural types only). */

import type { Flags } from './flags.ts';
import type { RequestLike, Visitor } from './visitor.ts';

export interface ExpressResponseLike {
  locals?: Record<string, unknown>;
  append?(name: string, value: string): unknown;
  getHeader?(name: string): number | string | string[] | undefined;
  setHeader?(name: string, value: string | string[]): unknown;
}

export interface HxFlagsExpressOptions {
  attributes?:
    Record<string, unknown> | ((req: RequestLike) => Record<string, unknown> | undefined);
}

function appendCookies(res: ExpressResponseLike, cookies: string[]): void {
  if (cookies.length === 0) return;
  if (typeof res.append === 'function') {
    for (const c of cookies) res.append('Set-Cookie', c);
    return;
  }
  const existing = res.getHeader?.('Set-Cookie');
  const prior =
    existing === undefined ? [] : Array.isArray(existing) ? existing : [String(existing)];
  res.setHeader?.('Set-Cookie', [...prior, ...cookies]);
}

/**
 * Computes the visitor, appends its cookies to the response (existing `Set-Cookie` headers stay),
 * stores it on `res.locals.hxFlags`, and calls `next()`; failures go to `next(err)`.
 */
export function hxFlagsExpress(
  flags: Flags,
  opts: HxFlagsExpressOptions = {},
): (req: RequestLike, res: ExpressResponseLike, next: (err?: unknown) => void) => Promise<void> {
  return async (req, res, next) => {
    try {
      const attributes =
        typeof opts.attributes === 'function' ? opts.attributes(req) : opts.attributes;
      const visitor: Visitor = await flags.visitor(req, attributes ? { attributes } : {});
      appendCookies(res, visitor.setCookie);
      res.locals ??= {};
      res.locals.hxFlags = visitor;
    } catch (e) {
      next(e);
      return;
    }
    next();
  };
}
