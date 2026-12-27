/** Cookie helpers. The tracker never writes `_hx_id`; it only reads it and expires it. */

import { CONSENT_COOKIE_MAX_AGE, CONSENT_COOKIE_NAME } from '@wrapt/analytics-core';

export const ID_COOKIE = '_hx_id';
export const SESSION_COOKIE = '_hx_sid';

export function readCookie(doc: Document, name: string): string | undefined {
  let raw = '';
  try {
    raw = doc.cookie;
  } catch {
    return undefined;
  }
  for (const part of raw.split(';')) {
    const eq = part.indexOf('=');
    if (eq < 0) continue;
    if (part.slice(0, eq).trim() === name) {
      const v = part.slice(eq + 1).trim();
      return v === '' ? undefined : v;
    }
  }
  return undefined;
}

/** The host and every parent domain: `a.b.example.com` → itself, `b.example.com`, `example.com`. */
export function domainLevels(host: string): string[] {
  if (host === '' || /^[\d.]+$/.test(host) || host.includes(':')) return [];
  const parts = host.split('.');
  const out: string[] = [];
  for (let i = 0; i < parts.length - 1; i++) out.push(parts.slice(i).join('.'));
  return out;
}

/** Expired writes for the host-only cookie and for every domain level. */
export function expireCookie(doc: Document, host: string, name: string): void {
  const base = `${name}=; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path=/`;
  const attempts = [base, ...domainLevels(host).map((d) => `${base}; Domain=${d}`)];
  for (const a of attempts) {
    try {
      doc.cookie = a;
    } catch {
      /* ignore */
    }
  }
}

export function writeConsentMirror(doc: Document, value: string, secure: boolean): void {
  try {
    doc.cookie = `${CONSENT_COOKIE_NAME}=${encodeURIComponent(value)}; Max-Age=${CONSENT_COOKIE_MAX_AGE}; Path=/; SameSite=Lax${secure ? '; Secure' : ''}`;
  } catch {
    /* ignore */
  }
}
