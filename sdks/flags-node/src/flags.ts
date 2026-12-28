/**
 * The Node flags client (plan D5, D7, D9): payload delivery and polling, product evaluators and the
 * server-render visitor helper, on top of the shared engine in `@wrapt/flags-core`.
 */

import type { WireConsent } from '@wrapt/analytics-core';
import type { Analytics } from '@wrapt/analytics-node';
import {
  FlagsEngine,
  type Exposure,
  type FlagsStats,
  type Scope,
  type ScopeInput,
} from '@wrapt/flags-core';
import { BUILTIN_POLICY_KEYS, PolicyProvider } from './policy.ts';
import { LIBRARY_NAME, LIBRARY_VERSION } from './version.ts';
import { buildVisitor, type RequestLike, type Visitor, type VisitorOptions } from './visitor.ts';

export type Evaluator = Scope;

export interface FlagsLogger {
  debug?(message: string): void;
  warn?(message: string): void;
}

export interface FlagsOptions {
  /** The SDK client key; names the payload object `{flagsHost}/{clientKey}.json`. */
  clientKey: string;
  /** Base URL of the payload objects, ending in `.../flags/v1`. There is no default. */
  flagsHost: string;
  /** The server analytics SDK that carries the exposures and holds the group memory. */
  analytics: Analytics;
  /** `prod`/`production` turns the `X-Hx-Force` header off. */
  environment?: string;
  /** Default 30,000; 0 turns polling off. */
  pollIntervalMs?: number;
  /** Default 10,000. */
  fetchTimeoutMs?: number;
  /** Where `GET /_hx/policy` lives (the collector's public host); needed by `visitor()`. */
  apiHost?: string;
  /** Overrides `{apiHost}/_hx/policy`. */
  policyUrl?: string;
  /** Extra policy verification keys: `kid` to base64url raw 32-byte Ed25519 public key. */
  policyKeys?: Record<string, string>;
  /**
   * Default `cloudfront-viewer-country`. Without a country in it the strictest mode of the policy
   * applies.
   */
  countryHeader?: string;
  cookieDomain?: string;
  /** Default true; false only for tests over plain HTTP. */
  secureCookies?: boolean;
  /** What the browser fetches payloads from (the bootstrap's `flags_host`); default `flagsHost`. */
  browserFlagsHost?: string;
  /** Milliseconds; for tests. */
  now?: () => number;
  logger?: FlagsLogger;
}

export interface EvaluatorIdentity {
  userId?: string;
  anonymousId?: string;
  accountId?: string;
  attributes?: Record<string, unknown>;
  consent?: Partial<WireConsent>;
  /** QA forcing: experiment key to variation key. Forced results never log an exposure. */
  forced?: Record<string, string>;
  /** Default true; false evaluates without logging exposures. */
  tracking?: boolean;
}

export interface NodeFlagsStats extends FlagsStats {
  exposureNoIdentity: number;
  fetchErrors: number;
  policyErrors: number;
}

const DEFAULT_POLL_MS = 30_000;
const DEFAULT_FETCH_TIMEOUT_MS = 10_000;

interface ExposureMeta {
  userId?: string;
  anonymousId?: string;
  consent?: Partial<WireConsent>;
}

export class Flags {
  readonly #opts: FlagsOptions;
  readonly #engine: FlagsEngine;
  readonly #policy: PolicyProvider;
  readonly #meta = new WeakMap<ScopeInput, ExposureMeta>();
  readonly #url: string;
  readonly #ready: Promise<void>;
  #etag: string | undefined;
  #timer: ReturnType<typeof setInterval> | undefined;
  #inflight: Promise<void> | undefined;
  #fetchErrors = 0;
  #jsonErrors = 0;
  #policyErrors = 0;
  #noIdentity = 0;

  constructor(opts: FlagsOptions) {
    if (!opts.clientKey) throw new Error('Flags: clientKey is required');
    if (!opts.flagsHost) throw new Error('Flags: flagsHost is required (there is no default host)');
    this.#opts = opts;
    this.#url = `${opts.flagsHost.replace(/\/+$/, '')}/${encodeURIComponent(opts.clientKey)}.json`;
    this.#engine = new FlagsEngine({
      sdk: LIBRARY_NAME,
      sdkVersion: LIBRARY_VERSION,
      ...(opts.now ? { now: opts.now } : {}),
      onExposure: (exposure, scope) => {
        this.#expose(exposure, scope);
      },
    });
    const policyUrl =
      opts.policyUrl ??
      (opts.apiHost ? `${opts.apiHost.replace(/\/+$/, '')}/_hx/policy` : undefined);
    this.#policy = new PolicyProvider({
      url: policyUrl,
      keys: { ...BUILTIN_POLICY_KEYS, ...opts.policyKeys },
      fetchTimeoutMs: opts.fetchTimeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS,
      now: this.now,
      onError: (m) => {
        this.#policyErrors++;
        opts.logger?.warn?.(m);
      },
    });

    this.#ready = this.refresh();
    const every = opts.pollIntervalMs ?? DEFAULT_POLL_MS;
    if (every > 0) {
      this.#timer = setInterval(() => {
        void this.refresh();
      }, every);
      this.#timer.unref();
    }
  }

  /** Current time in milliseconds. */
  readonly now = (): number => (this.#opts.now ? this.#opts.now() : Date.now());

  /** Resolves after the first payload attempt, whether it worked or not. Never rejects. */
  ready(): Promise<void> {
    return this.#ready;
  }

  /** Stops polling. Evaluators keep working on the last payload. Idempotent. */
  close(): void {
    if (this.#timer) clearInterval(this.#timer);
    this.#timer = undefined;
  }

  /** One fetch of the latest payload now (single flight). Never rejects. */
  refresh(): Promise<void> {
    this.#inflight ??= this.#fetch().finally(() => {
      this.#inflight = undefined;
    });
    return this.#inflight;
  }

  stats(): NodeFlagsStats {
    const s = this.#engine.stats();
    return {
      ...s,
      payloadErrors: s.payloadErrors + this.#jsonErrors,
      exposureNoIdentity: this.#noIdentity,
      fetchErrors: this.#fetchErrors,
      policyErrors: this.#policyErrors,
    };
  }

  /** Evaluates for a product identity; exposures are logged through the analytics SDK. */
  evaluator(id: EvaluatorIdentity = {}): Evaluator {
    const ident: { userId?: string; anonymousId?: string } = {
      ...(id.userId ? { userId: id.userId } : {}),
      ...(id.anonymousId ? { anonymousId: id.anonymousId } : {}),
    };
    const account =
      id.accountId ??
      (ident.userId || ident.anonymousId
        ? this.#opts.analytics.groupsFor(ident).account
        : undefined);
    const input: ScopeInput = {
      ids: {
        ...(id.anonymousId ? { visitorId: id.anonymousId } : {}),
        ...(id.userId ? { userId: id.userId } : {}),
        ...(account ? { accountId: account } : {}),
      },
      ...(id.attributes ? { attributes: id.attributes } : {}),
      ...(id.forced ? { forced: id.forced } : {}),
      tracking: id.tracking ?? true,
      source: 'server',
    };
    this.#meta.set(input, { ...ident, ...(id.consent ? { consent: id.consent } : {}) });
    return this.#engine.scope(input);
  }

  /** Server-render helper: issuer rule, `_hx_id` cookie, QA forcing and the browser bootstrap. */
  visitor(req: RequestLike, opts: VisitorOptions = {}): Promise<Visitor> {
    return buildVisitor(
      {
        engine: this.#engine,
        policy: this.#policy,
        clientKey: this.#opts.clientKey,
        flagsHost: this.#opts.flagsHost,
        ...(this.#opts.browserFlagsHost ? { browserFlagsHost: this.#opts.browserFlagsHost } : {}),
        ...(this.#opts.environment ? { environment: this.#opts.environment } : {}),
        countryHeader: (this.#opts.countryHeader ?? 'cloudfront-viewer-country').toLowerCase(),
        ...(this.#opts.cookieDomain ? { cookieDomain: this.#opts.cookieDomain } : {}),
        secureCookies: this.#opts.secureCookies ?? true,
        now: this.now,
      },
      req,
      opts,
    );
  }

  #expose(exposure: Exposure, scope: ScopeInput): void {
    const meta = this.#meta.get(scope);
    if (!meta || (!meta.userId && !meta.anonymousId)) {
      this.#noIdentity++;
      return;
    }
    this.#opts.analytics.track({
      ...(meta.userId ? { userId: meta.userId } : {}),
      ...(meta.anonymousId ? { anonymousId: meta.anonymousId } : {}),
      event: 'experiment_exposure',
      properties: { ...exposure },
      ...(meta.consent ? { consent: meta.consent } : {}),
    });
  }

  async #fetch(): Promise<void> {
    try {
      const res = await fetch(this.#url, {
        headers: this.#etag ? { 'If-None-Match': this.#etag } : {},
        signal: AbortSignal.timeout(this.#opts.fetchTimeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS),
      });
      if (res.status === 304) return;
      if (!res.ok) {
        this.#fetchErrors++;
        this.#opts.logger?.warn?.(`flags: HTTP ${res.status} from ${this.#url}`);
        return;
      }
      const text = await res.text();
      let body: unknown;
      try {
        body = JSON.parse(text) as unknown;
      } catch {
        this.#jsonErrors++;
        this.#opts.logger?.warn?.('flags: payload is not valid JSON; keeping the last good one');
        return;
      }
      const result = this.#engine.setPayload(body);
      if (result.ok) this.#etag = res.headers.get('etag') ?? undefined;
      else this.#opts.logger?.warn?.(`flags: payload rejected: ${result.error}`);
    } catch (e) {
      this.#fetchErrors++;
      this.#opts.logger?.warn?.(
        `flags: fetch failed: ${e instanceof Error ? e.message : String(e)}`,
      );
    }
  }
}
