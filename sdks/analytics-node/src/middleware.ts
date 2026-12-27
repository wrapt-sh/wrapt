/**
 * Request middleware that reads the visitor's `_hx_id` cookie (UUID format checked, otherwise
 * ignored). Structural types only: no express or fastify dependency. It never sets cookies; only the
 * issuers of ADR-0068 do.
 */

import { UUID_RE } from '@wrapt/analytics-core';

export const ID_COOKIE_NAME = '_hx_id';

export interface HxRequestState {
  anonymousId?: string;
}

/** Returns the `_hx_id` value when it is a UUID, else undefined. */
export function anonymousIdFromCookieHeader(
  header: string | readonly string[] | null | undefined,
): string | undefined {
  if (!header) return undefined;
  const text = typeof header === 'string' ? header : header.join('; ');
  for (const part of text.split(';')) {
    const eq = part.indexOf('=');
    if (eq < 0) continue;
    if (part.slice(0, eq).trim() !== ID_COOKIE_NAME) continue;
    let value = part.slice(eq + 1).trim();
    if (value.startsWith('"') && value.endsWith('"') && value.length >= 2) {
      value = value.slice(1, -1);
    }
    try {
      value = decodeURIComponent(value);
    } catch {
      return undefined;
    }
    return UUID_RE.test(value) ? value : undefined;
  }
  return undefined;
}

function stateFrom(
  headers: { cookie?: string | string[] | undefined } | undefined,
): HxRequestState {
  const id = anonymousIdFromCookieHeader(headers?.cookie);
  return id === undefined ? {} : { anonymousId: id };
}

export interface HxRequestLike {
  headers: { cookie?: string | string[] | undefined };
  hx?: HxRequestState | undefined;
}

/** Express/Connect middleware: sets `req.hx = {anonymousId?}`. */
export function hxExpress(): (req: HxRequestLike, res: unknown, next: () => void) => void {
  return (req, _res, next) => {
    req.hx = stateFrom(req.headers);
    next();
  };
}

/** Fastify `onRequest` hook: sets `request.hx = {anonymousId?}`. */
export function hxFastify(request: HxRequestLike, _reply: unknown, done: () => void): void {
  request.hx = stateFrom(request.headers);
  done();
}
