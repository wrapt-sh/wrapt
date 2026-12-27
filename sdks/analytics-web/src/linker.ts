/** Cross-domain linker `_hxl=<anonymous_id>.<unix_ts>.<sig>` (ADR-0062, D5). */

import { UUID_RE } from '@wrapt/analytics-core';

export const LINKER_PARAM = '_hxl';
const KEY = 'hx-linker-v1';
export const LINKER_MAX_AGE_S = 120;

const enc = new TextEncoder();

export async function signLinker(subtle: SubtleCrypto, id: string, ts: number): Promise<string> {
  const key = await subtle.importKey(
    'raw',
    enc.encode(KEY),
    { name: 'HMAC', hash: 'SHA-256' },
    false,
    ['sign'],
  );
  const mac = new Uint8Array(await subtle.sign('HMAC', key, enc.encode(`${id}.${ts}`)));
  let hex = '';
  for (const b of mac) hex += b.toString(16).padStart(2, '0');
  return hex.slice(0, 16);
}

export async function makeToken(subtle: SubtleCrypto, id: string, nowMs: number): Promise<string> {
  const ts = Math.floor(nowMs / 1000);
  return `${id}.${ts}.${await signLinker(subtle, id, ts)}`;
}

/** Returns the anonymous id when the token is well formed, fresh and correctly signed. */
export async function verifyToken(
  subtle: SubtleCrypto,
  token: string,
  nowMs: number,
): Promise<string | undefined> {
  const parts = token.split('.');
  if (parts.length !== 3) return undefined;
  const [id, tsRaw, sig] = parts as [string, string, string];
  if (!UUID_RE.test(id) || !/^\d{1,12}$/.test(tsRaw)) return undefined;
  const age = Math.floor(nowMs / 1000) - Number(tsRaw);
  if (age > LINKER_MAX_AGE_S || age < -LINKER_MAX_AGE_S) return undefined;
  try {
    return (await signLinker(subtle, id, Number(tsRaw))) === sig ? id : undefined;
  } catch {
    return undefined;
  }
}
