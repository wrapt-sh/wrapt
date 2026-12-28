/**
 * The signed consent policy (ADR-0068 "Who may set an identifier", plan D6): a compact JWS with
 * `{"alg":"EdDSA","kid"}`, verified with Ed25519 against a keyring of `kid` to raw public key.
 */

import { createPublicKey, verify } from 'node:crypto';

export type PolicyMode = 'consent_required' | 'exempt_measurement' | 'full';
/** Strictest first. */
const MODES: readonly PolicyMode[] = ['consent_required', 'exempt_measurement', 'full'];

export interface PolicyDocument {
  version: number;
  issued_at: number;
  expires_at: number;
  default_mode: PolicyMode;
  modes: Record<string, PolicyMode>;
  consent_cookie: string;
}

export type PolicyReason = 'signature' | 'kid' | 'alg' | 'expired' | 'format';
export type PolicyResult =
  { ok: true; policy: PolicyDocument } | { ok: false; reason: PolicyReason };

/**
 * Public keys shipped with the SDK (`kid` to base64url raw 32-byte Ed25519 key). Empty until DT3
 * creates the production key pair (an owner action); until then `policyKeys` supplies the keys and
 * without any key every render fails closed (`consent_required` everywhere).
 */
export const BUILTIN_POLICY_KEYS: Readonly<Record<string, string>> = {};

const B64URL = /^[A-Za-z0-9_-]*$/;

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function isMode(v: unknown): v is PolicyMode {
  return (MODES as readonly unknown[]).includes(v);
}

function shapeOk(p: unknown): p is PolicyDocument {
  if (!isObj(p)) return false;
  if (!Number.isInteger(p.version) || (p.version as number) < 0) return false;
  if (!Number.isInteger(p.issued_at) || !Number.isInteger(p.expires_at)) return false;
  if (!isMode(p.default_mode) || !isObj(p.modes)) return false;
  for (const [cc, m] of Object.entries(p.modes)) {
    if (!/^[A-Z]{2}$/.test(cc) || !isMode(m)) return false;
  }
  return typeof p.consent_cookie === 'string' && p.consent_cookie !== '';
}

function decodeJson(segment: string): unknown {
  try {
    return JSON.parse(Buffer.from(segment, 'base64url').toString('utf8')) as unknown;
  } catch {
    return undefined;
  }
}

/**
 * Check order: structure and JSON header (`format`), `alg` (`alg`), `kid` (`kid`), signature
 * (`signature`), payload shape (`format`), `expires_at <= now` (`expired`).
 */
export function verifyPolicy(
  token: string,
  keys: Readonly<Record<string, string>>,
  nowSeconds: number,
): PolicyResult {
  const parts = token.split('.');
  if (parts.length !== 3 || !parts.every((p) => B64URL.test(p)))
    return { ok: false, reason: 'format' };
  const [h, p, s] = parts as [string, string, string];
  const header = decodeJson(h);
  if (!isObj(header)) return { ok: false, reason: 'format' };
  if (header.alg !== 'EdDSA') return { ok: false, reason: 'alg' };
  const raw =
    typeof header.kid === 'string' && Object.hasOwn(keys, header.kid)
      ? keys[header.kid]
      : undefined;
  if (raw === undefined) return { ok: false, reason: 'kid' };
  let good = false;
  try {
    const key = createPublicKey({ key: { kty: 'OKP', crv: 'Ed25519', x: raw }, format: 'jwk' });
    good = verify(null, Buffer.from(`${h}.${p}`), key, Buffer.from(s, 'base64url'));
  } catch {
    good = false;
  }
  if (!good) return { ok: false, reason: 'signature' };
  const policy = decodeJson(p);
  if (!shapeOk(policy)) return { ok: false, reason: 'format' };
  if (policy.expires_at <= nowSeconds) return { ok: false, reason: 'expired' };
  return { ok: true, policy };
}

/**
 * The country a header value names, in upper case; `undefined` when it names none: no value, not
 * two ASCII letters (Cloudflare sends `T1` for Tor), or the codes `XX` and `ZZ`, which stand for
 * "unknown". Letters are checked before `toUpperCase()`, which turns "ß" into "SS".
 */
function countryOf(value: string | undefined): string | undefined {
  const code = /^[ \t]*([A-Za-z]{2})[ \t]*$/.exec(value ?? '')?.[1]?.toUpperCase();
  return code === 'XX' || code === 'ZZ' ? undefined : code;
}

/**
 * The collection mode for the value of the country header. A country without an entry gets
 * `default_mode`. An unknown country gets the strictest mode anywhere in the document: the visitor
 * may be in any of its countries.
 */
export function modeFor(policy: PolicyDocument, countryHeader: string | undefined): PolicyMode {
  const country = countryOf(countryHeader);
  if (country !== undefined) return policy.modes[country] ?? policy.default_mode;
  const used = new Set([policy.default_mode, ...Object.values(policy.modes)]);
  return MODES.find((m) => used.has(m)) ?? 'consent_required';
}

const MAX_CACHE_MS = 3_600_000;
const RETRY_AFTER_FAILURE_MS = 5_000;

export interface PolicyProviderOptions {
  url?: string | undefined;
  keys: Readonly<Record<string, string>>;
  fetchTimeoutMs?: number;
  /** Milliseconds. */
  now: () => number;
  onError: (message: string) => void;
}

/** Fetches, verifies and caches the policy. `get()` is `undefined` when there is no valid policy. */
export class PolicyProvider {
  #policy: PolicyDocument | undefined;
  #fetchedAt = 0;
  #failedAt: number | undefined;
  #inflight: Promise<void> | undefined;

  constructor(private readonly opts: PolicyProviderOptions) {}

  async get(): Promise<PolicyDocument | undefined> {
    const now = this.opts.now();
    if (this.#fresh(now)) return this.#policy;
    const backoff = this.#failedAt !== undefined && now - this.#failedAt < RETRY_AFTER_FAILURE_MS;
    if (!backoff) {
      this.#inflight ??= this.#refresh().finally(() => {
        this.#inflight = undefined;
      });
    }
    if (this.#inflight) await this.#inflight;
    return this.#valid(this.opts.now()) ? this.#policy : undefined;
  }

  #valid(now: number): boolean {
    return this.#policy !== undefined && this.#policy.expires_at * 1000 > now;
  }

  #fresh(now: number): boolean {
    return this.#valid(now) && now - this.#fetchedAt < MAX_CACHE_MS;
  }

  async #refresh(): Promise<void> {
    const fail = (message: string): void => {
      this.#failedAt = this.opts.now();
      this.opts.onError(message);
    };
    if (!this.opts.url) {
      fail('policy: no policy URL configured');
      return;
    }
    try {
      const res = await fetch(this.opts.url, {
        signal: AbortSignal.timeout(this.opts.fetchTimeoutMs ?? 10_000),
      });
      if (!res.ok) {
        fail(`policy: HTTP ${res.status}`);
        return;
      }
      const now = this.opts.now();
      const result = verifyPolicy(
        (await res.text()).trim(),
        this.opts.keys,
        Math.floor(now / 1000),
      );
      if (!result.ok) {
        fail(`policy: rejected (${result.reason})`);
        return;
      }
      this.#policy = result.policy;
      this.#fetchedAt = now;
      this.#failedAt = undefined;
    } catch (e) {
      fail(`policy: ${e instanceof Error ? e.message : String(e)}`);
    }
  }
}
