/**
 * Server-render visitor helper (plan D6, D9, D10): the ADR-0068 issuer rule, the `_hx_id` cookie,
 * QA forcing and the bootstrap that hands the render's decisions to the browser module.
 */

import {
  CONSENT_COOKIE_NAME,
  decodeConsentCookie,
  mayIssueVisitorId,
  uuidv7,
} from '@wrapt/analytics-core';
import { formatForce, parseForce, type FlagsEngine, type Scope } from '@wrapt/flags-core';
import type { PolicyMode, PolicyProvider } from './policy.ts';

export interface RequestLike {
  headers: Record<string, string | string[] | undefined>;
  url?: string | undefined;
  /** Express: the unmounted URL; preferred over `url`. */
  originalUrl?: string | undefined;
}

export interface VisitorOptions {
  attributes?: Record<string, unknown>;
}

export interface Bootstrap {
  client_key: string;
  flags_host: string;
  /** `null` when the instance has no payload: the browser must serve defaults for this view. */
  payload_version: string | null;
  attributes: Record<string, unknown>;
  assigned: Record<string, string>;
  /** Whether this render was enrolled; the browser must not enrol an unenrolled render later. */
  enrolled: boolean;
  forced?: Record<string, string>;
  source: 'server';
}

export interface Visitor {
  enrolled: boolean;
  visitorId?: string;
  mode: PolicyMode;
  /** `Set-Cookie` header values to add to the response. */
  setCookie: string[];
  /** Evaluates with tracking off: a server render never logs exposures. */
  evaluator: Scope;
  bootstrap(): Bootstrap;
  /** A `<script>` that merges the bootstrap into `self.__hxf`. */
  bootstrapScript(): string;
}

export interface VisitorContext {
  engine: FlagsEngine;
  policy: PolicyProvider;
  clientKey: string;
  flagsHost: string;
  browserFlagsHost?: string;
  environment?: string;
  /** Lower case. */
  countryHeader: string;
  cookieDomain?: string;
  secureCookies: boolean;
  now: () => number;
}

const RESERVED = new Set(['visitor_id', 'user_id', 'account_id']);
const ID_COOKIE = '_hx_id';
const FORCE_COOKIE = '_hx_force';
const ID_MAX_AGE = 33_696_000;
const V7 = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

function headerValue(headers: RequestLike['headers'], lowerName: string): string | undefined {
  for (const [k, v] of Object.entries(headers)) {
    if (k.toLowerCase() !== lowerName) continue;
    const s = Array.isArray(v) ? v.join('; ') : v;
    return s;
  }
  return undefined;
}

/** First occurrence wins; values stay raw (percent-encoded). */
function parseCookies(header: string | undefined): Map<string, string> {
  const out = new Map<string, string>();
  if (!header) return out;
  for (const part of header.split(';')) {
    const eq = part.indexOf('=');
    if (eq < 0) continue;
    const name = part.slice(0, eq).trim();
    if (name !== '' && !out.has(name)) out.set(name, part.slice(eq + 1).trim());
  }
  return out;
}

function decode(raw: string): string | undefined {
  let v = raw;
  if (v.length >= 2 && v.startsWith('"') && v.endsWith('"')) v = v.slice(1, -1);
  try {
    return decodeURIComponent(v);
  } catch {
    return undefined;
  }
}

function queryParam(url: string | undefined, name: string): string | null {
  if (!url) return null;
  try {
    return new URL(url, 'http://localhost').searchParams.get(name);
  } catch {
    return null;
  }
}

const UNSAFE_IN_SCRIPT = new RegExp(`[<>&${String.fromCharCode(0x2028, 0x2029)}]`, 'g');

/** Escapes what could end a `<script>` or break a JS string; the JSON stays valid and equal. */
function escapeJson(json: string): string {
  return json.replace(
    UNSAFE_IN_SCRIPT,
    (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, '0')}`,
  );
}

export async function buildVisitor(
  ctx: VisitorContext,
  req: RequestLike,
  opts: VisitorOptions,
): Promise<Visitor> {
  const cookies = parseCookies(headerValue(req.headers, 'cookie'));

  // Mode: fail closed without a valid policy.
  const policy = await ctx.policy.get();
  const country = headerValue(req.headers, ctx.countryHeader)?.trim().toUpperCase();
  let mode: PolicyMode = 'consent_required';
  if (policy) {
    mode =
      country !== undefined && Object.hasOwn(policy.modes, country)
        ? (policy.modes[country] ?? policy.default_mode)
        : policy.default_mode;
  }

  // Issuer rule (ADR-0068): the consent mirror decides whether an identifier may exist.
  const consentRaw = cookies.get(CONSENT_COOKIE_NAME);
  const mirror = decodeConsentCookie(consentRaw)?.choice;
  const allowed = mayIssueVisitorId(mode, mirror);
  const setCookie: string[] = [];
  let visitorId: string | undefined;
  if (allowed) {
    const existing = decode(cookies.get(ID_COOKIE) ?? '');
    if (existing !== undefined && V7.test(existing)) {
      visitorId = existing;
    } else {
      visitorId = uuidv7(ctx.now());
      setCookie.push(
        `${ID_COOKIE}=${visitorId}; Path=/; Max-Age=${ID_MAX_AGE}; SameSite=Lax` +
          (ctx.secureCookies ? '; Secure' : '') +
          (ctx.cookieDomain ? `; Domain=${ctx.cookieDomain}` : ''),
      );
    }
  }

  // QA forcing (ABT-FR-35): query replaces the cookie; the header only outside production.
  const accepted = (m: Record<string, string>): Record<string, string> => m;
  const query = queryParam(req.originalUrl ?? req.url, 'hx_force');
  const cookieForce = decode(cookies.get(FORCE_COOKIE) ?? '');
  const base = query !== null ? accepted(parseForce(query)) : accepted(parseForce(cookieForce));
  let forced = base;
  if (query !== null) {
    if (query.trim() === '') {
      setCookie.push(`${FORCE_COOKIE}=; Max-Age=0; Path=/; SameSite=Lax`);
    } else if (Object.keys(base).length > 0) {
      setCookie.push(
        `${FORCE_COOKIE}=${encodeURIComponent(formatForce(base))}; Max-Age=86400; Path=/; SameSite=Lax`,
      );
    }
  }
  const prod = /^(prod|production)$/i.test(ctx.environment ?? '');
  if (!prod) {
    const h = headerValue(req.headers, 'x-hx-force');
    if (h !== undefined) forced = { ...forced, ...accepted(parseForce(h)) };
  }

  // Reserved unit attributes are never the caller's: the issuer rule sets visitor_id, and the
  // bootstrap carries none of them (the browser uses its live ids; a CDN may cache the page).
  const callerAttributes: Record<string, unknown> = Object.fromEntries(
    Object.entries(opts.attributes ?? {}).filter(([k]) => !RESERVED.has(k)),
  );
  const attributes: Record<string, unknown> = { ...callerAttributes };
  if (visitorId !== undefined) attributes.visitor_id = visitorId;

  const hasForced = Object.keys(forced).length > 0;
  // One snapshot per visitor: the scope captures the engine's feature and experiment maps now, so
  // the version is read in the same synchronous step; a later load must not change either.
  const payloadVersion = ctx.engine.payloadVersion() ?? null;
  const scope = ctx.engine.scope({
    attributes,
    ...(hasForced ? { forced } : {}),
    tracking: false,
    source: 'server',
  });

  const bootstrap = (): Bootstrap => ({
    client_key: ctx.clientKey,
    flags_host: ctx.browserFlagsHost ?? ctx.flagsHost,
    payload_version: payloadVersion,
    attributes: callerAttributes,
    assigned: scope.assigned(),
    enrolled: visitorId !== undefined,
    ...(hasForced ? { forced: { ...forced } } : {}),
    source: 'server',
  });

  return {
    enrolled: visitorId !== undefined,
    ...(visitorId !== undefined ? { visitorId } : {}),
    mode,
    setCookie,
    evaluator: scope,
    bootstrap,
    bootstrapScript: () =>
      `<script>self.__hxf=Object.assign(self.__hxf||{},${escapeJson(JSON.stringify(bootstrap()))});</script>`,
  };
}
