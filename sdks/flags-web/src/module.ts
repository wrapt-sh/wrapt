/**
 * `hx.flags`: deterministic, consent-aware flag evaluation in the browser (ADR-0071 sections 5-7,
 * plan D5, D8, D10). Evaluation is `@wrapt/flags-core`; exposures travel through the tracker.
 */

import type { JsonObject } from '@wrapt/analytics-core';
import {
  FlagsEngine,
  formatForce,
  parseForce,
  type FlagsStats,
  type Scope,
  type ScopeInput,
  type Source,
} from '@wrapt/flags-core';
import type { WebModule, WebModuleHost } from '@wrapt/analytics-web';
import { CookieStickyBucketService } from './sticky.ts';
import { LIBRARY_NAME, LIBRARY_VERSION } from './version.ts';

/** The page configuration, `self.__hxf` (rendered by the server or edge helper, ADR section 7). */
export interface FlagsConfig {
  client_key?: string;
  /** Base URL of the payload objects, ending in `/flags/v1`. */
  flags_host?: string;
  /** Inline payload (client-side fallback); wins over any fetch. */
  payload?: unknown;
  /** The version the server rendered with; `null` means it rendered without any payload. */
  payload_version?: string | null;
  /** The caller's attributes, never unit ids. */
  attributes?: Record<string, unknown>;
  /** The hand-off hint: experiment key to the variation the server rendered. */
  assigned?: Record<string, string>;
  /** Whether the render enrolled the visitor in an experiment; absent from older servers. */
  enrolled?: boolean;
  /** QA forcing accepted by the server (experiment key to variation key). */
  forced?: Record<string, string>;
  /** Who rendered: the hint's `source`. */
  source?: Source;
  /** Refresh period while the page is visible; default 30,000; 0 turns it off. */
  poll_interval_ms?: number;
  /** Anti-flicker window; default and maximum 300. */
  guard_timeout_ms?: number;
}

/** Injectable environment (tests). */
export interface FlagsEnv {
  win?: Window & typeof globalThis;
  fetch?: typeof fetch;
  now?: () => number;
}

export interface WebFlagsStats extends FlagsStats {
  /** The server rendered without a payload: this page view serves fallbacks only. */
  unassignedRender: boolean;
  payloadVersion: string | null;
  fetches: number;
  fetchErrors: number;
  refreshes: number;
  guardTimeouts: number;
  /** Exposures held back because the anti-flicker guard timed out. */
  guardSuppressed: number;
}

export interface FlagsApi {
  /** Resolves after the first payload attempt, successful or not. */
  ready(): Promise<void>;
  isOn(key: string): boolean;
  getValue<T>(key: string, fallback: T): T;
  /** The variation key, or `undefined` when the visitor is not in the experiment. */
  getVariant(experimentKey: string): string | undefined;
  /** Logs the exposure of an experiment the server template rendered. */
  track(experimentKey: string): void;
  setAttributes(attrs: Record<string, unknown>): void;
  stats(): WebFlagsStats;
}

export interface FlagsModule extends WebModule {
  api: FlagsApi;
  /** Stops timers and listeners and removes the guard (tests, SPA teardown). */
  dispose(): void;
}

const GUARD_CLASS = 'hx-flags-guard';
const CONTROL_CLASS = 'hx-flags-control';
const GUARD_MAX_MS = 300;
const POLL_MS = 25;
const FETCH_TIMEOUT_MS = 10_000;
const DEFAULT_REFRESH_MS = 30_000;
const FORCE_COOKIE = '_hx_force';
const RESERVED = ['visitor_id', 'user_id', 'account_id'];
const SOURCES: string[] = ['browser', 'server', 'edge'];

type Obj = Record<string, unknown>;

function isObj(v: unknown): v is Obj {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function stringMap(v: unknown): Record<string, string> {
  const out: Record<string, string> = {};
  if (!isObj(v)) return out;
  for (const [k, x] of Object.entries(v)) if (typeof x === 'string') out[k] = x;
  return out;
}

export function createFlagsModule(config: FlagsConfig = {}, env: FlagsEnv = {}): FlagsModule {
  const win = env.win ?? (globalThis as unknown as Window & typeof globalThis);
  const doc = win.document;
  const now = env.now ?? ((): number => Date.now());
  const doFetch: typeof fetch = env.fetch ?? ((...a) => globalThis.fetch(...a));

  let host: WebModuleHost | undefined;
  let cfg: FlagsConfig = {};
  let disposed = false;
  let unassigned = false;
  let forced: Record<string, string> = {};
  let attrs: Record<string, unknown> = {};
  let assigned: Record<string, string> | undefined;
  let hintSource: Source = 'server';
  /**
   * The server or edge rendered the unenrolled control (`enrolled: false`): the HTML on screen is
   * the control, so a template `track()` for an experiment without a hint must log nothing.
   */
  let renderedUnenrolled = false;
  /** Version the hint belongs to: the bootstrap's, or the first payload's. */
  let hintVersion: string | undefined;
  let hintVersionSet = false;

  const counters = {
    fetches: 0,
    fetchErrors: 0,
    refreshes: 0,
    guardTimeouts: 0,
    guardSuppressed: 0,
  };

  // ---- evaluation -------------------------------------------------------------------------

  const secure = (): boolean => win.location.protocol === 'https:';
  const sticky = new CookieStickyBucketService(doc, secure);
  const engine = new FlagsEngine({
    sdk: LIBRARY_NAME,
    sdkVersion: LIBRARY_VERSION,
    stickyBucketService: sticky,
    onExposure: (e) => {
      if (guard === 'timeout' && guardedKeys().has(e.experiment_key)) {
        counters.guardSuppressed += 1;
        return;
      }
      host?.track('experiment_exposure', e as unknown as JsonObject);
    },
  });

  let scope: Scope | undefined;
  let peekScope: Scope | undefined;
  let scopeKey = '';
  let revision = 0;

  function hintApplies(): boolean {
    return assigned !== undefined && hintVersionSet && engine.payloadVersion() === hintVersion;
  }

  /** The current scope: re-created when the payload, ids, attributes, forced map or consent change. */
  function currentScope(): Scope | undefined {
    return scopes(false);
  }

  /** The same evaluation without exposures: for deciding what to show before logging anything. */
  function silentScope(): Scope | undefined {
    return scopes(true);
  }

  function scopes(silent: boolean): Scope | undefined {
    if (!host || unassigned || !engine.hasPayload()) return undefined;
    const ids = host.ids();
    const mayDevice = host.mayUseDevice();
    const key = [ids.anonymousId, ids.userId, ids.groups.account, mayDevice, revision].join(
      '\u0000',
    );
    if (key !== scopeKey) {
      scope = undefined;
      peekScope = undefined;
      scopeKey = key;
    }
    const have = silent ? peekScope : scope;
    if (have) return have;
    const unitIds: NonNullable<ScopeInput['ids']> = {};
    if (ids.anonymousId !== undefined) unitIds.visitorId = ids.anonymousId;
    // Consent gates every unit type before enrolment and exposure dedupe: the tracker keeps the
    // identified user and account in memory after a withdrawal, but they must not be randomised
    // (and must not consume a dedupe entry) until analytics is allowed again (ADR-0071 s1, s6).
    if (mayDevice) {
      if (ids.userId !== undefined) unitIds.userId = ids.userId;
      if (ids.groups.account !== undefined) unitIds.accountId = ids.groups.account;
    }
    const hinted = hintApplies();
    const input: ScopeInput = {
      attributes: attrs,
      ids: unitIds,
      tracking: !silent,
      source: 'browser',
      sticky: !hinted && mayDevice && unitIds.visitorId !== undefined,
    };
    if (Object.keys(forced).length > 0) input.forced = forced;
    if (hinted && assigned) input.hint = { assigned, source: hintSource };
    const made = engine.scope(input);
    if (silent) peekScope = made;
    else scope = made;
    return made;
  }

  const invalidate = (): void => {
    revision += 1;
  };

  // ---- payload ----------------------------------------------------------------------------

  const base = (): string => (cfg.flags_host ?? '').replace(/\/+$/, '');
  const latestUrl = (): string => `${base()}/${encodeURIComponent(cfg.client_key ?? '')}.json`;
  const versionUrl = (v: string): string =>
    `${base()}/${encodeURIComponent(cfg.client_key ?? '')}/${encodeURIComponent(v)}.json`;
  const canFetch = (): boolean => !!cfg.client_key && !!cfg.flags_host;

  /** Deadline for one payload request, headers and body together; below the 30 s refresh period. */
  const deadlineMs = (): number => {
    const every = interval();
    return every > 0 ? Math.min(FETCH_TIMEOUT_MS, every) : FETCH_TIMEOUT_MS;
  };

  async function fetchJson(url: string, revalidate: boolean): Promise<unknown> {
    counters.fetches += 1;
    const ctl = new AbortController();
    const state = { timedOut: false };
    let timer: ReturnType<typeof setTimeout> | undefined;
    const deadline = new Promise<undefined>((resolve) => {
      timer = setTimeout(() => {
        state.timedOut = true;
        counters.fetchErrors += 1;
        ctl.abort();
        resolve(undefined);
      }, deadlineMs());
    });
    const work = (async (): Promise<unknown> => {
      try {
        const init: RequestInit = revalidate ? { cache: 'no-cache' } : {};
        init.signal = ctl.signal;
        const res = await doFetch(url, init);
        if (!res.ok) {
          if (!state.timedOut) counters.fetchErrors += 1;
          return undefined;
        }
        return await res.json();
      } catch {
        if (!state.timedOut) counters.fetchErrors += 1;
        return undefined;
      }
    })();
    try {
      return await Promise.race([work, deadline]);
    } finally {
      clearTimeout(timer);
    }
  }

  /**
   * Sticky bucketing is opt-in per experiment (`disableStickyBucketing: false`, D8). GrowthBook
   * treats a missing flag as "sticky when a service exists", so the default is made explicit here.
   */
  function stickyOptIn(raw: unknown): unknown {
    if (!isObj(raw) || !isObj(raw.features)) return raw;
    const features: Obj = {};
    for (const [k, def] of Object.entries(raw.features)) {
      if (!isObj(def) || !Array.isArray(def.rules)) {
        features[k] = def;
        continue;
      }
      features[k] = {
        ...def,
        rules: (def.rules as unknown[]).map((r) =>
          isObj(r) && Array.isArray(r.variations) && r.disableStickyBucketing !== false
            ? { ...r, disableStickyBucketing: true }
            : r,
        ),
      };
    }
    return { ...raw, features };
  }

  function applyPayload(raw: unknown): boolean {
    if (disposed) return false;
    const r = engine.setPayload(stickyOptIn(raw));
    if (!r.ok) return false;
    if (!hintVersionSet) {
      hintVersionSet = true;
      hintVersion =
        typeof cfg.payload_version === 'string' ? cfg.payload_version : engine.payloadVersion();
    }
    invalidate();
    flushPending();
    tryGuard();
    return true;
  }

  // ---- refresh (B1) -----------------------------------------------------------------------

  let readyResolve: () => void = () => undefined;
  const readyPromise = new Promise<void>((resolve) => {
    readyResolve = resolve;
  });
  let started = false;
  let lastFetchAt = 0;
  let refreshTimer: unknown;
  let inflight = false;

  const visible = (): boolean => doc.visibilityState !== 'hidden';
  const interval = (): number => {
    const v = cfg.poll_interval_ms;
    return typeof v === 'number' && v >= 0 ? v : DEFAULT_REFRESH_MS;
  };
  const refreshOn = (): boolean =>
    started && !disposed && !unassigned && interval() > 0 && canFetch();

  function clearRefresh(): void {
    if (refreshTimer !== undefined) clearTimeout(refreshTimer as ReturnType<typeof setTimeout>);
    refreshTimer = undefined;
  }

  function scheduleRefresh(delay: number): void {
    clearRefresh();
    if (!refreshOn() || !visible()) return;
    refreshTimer = setTimeout(() => {
      refreshTimer = undefined;
      void tickRefresh();
    }, delay);
  }

  async function tickRefresh(): Promise<void> {
    if (!refreshOn() || !visible() || inflight) return;
    inflight = true;
    lastFetchAt = now();
    try {
      const raw = await fetchJson(latestUrl(), true);
      if (raw !== undefined && !disposed) {
        const version =
          isObj(raw) && typeof raw.payload_version === 'string' ? raw.payload_version : undefined;
        if (version === undefined || version !== engine.payloadVersion()) {
          if (applyPayload(raw)) counters.refreshes += 1;
        }
      }
    } finally {
      inflight = false;
    }
    scheduleRefresh(interval());
  }

  function onVisibility(): void {
    if (!refreshOn()) return;
    if (!visible()) {
      clearRefresh();
      return;
    }
    const age = now() - lastFetchAt;
    if (age >= interval()) {
      clearRefresh();
      void tickRefresh();
    } else {
      scheduleRefresh(interval() - age);
    }
  }

  async function load(): Promise<void> {
    if (cfg.payload !== undefined) {
      applyPayload(cfg.payload);
    } else if (canFetch()) {
      lastFetchAt = now();
      const versioned = typeof cfg.payload_version === 'string';
      const raw = await fetchJson(
        versioned ? versionUrl(cfg.payload_version as string) : latestUrl(),
        !versioned,
      );
      if (raw !== undefined) applyPayload(raw);
    }
    started = true;
    scheduleRefresh(interval());
    readyResolve();
  }

  // ---- identity, consent, pending tracks --------------------------------------------------

  /** True once the visitor's identity can no longer change within this window. */
  function identitySettled(): boolean {
    if (!host || !host.inited()) return false;
    if (!host.mayUseDevice()) return true;
    return host.ids().anonymousId !== undefined;
  }

  let startedAt = 0;
  const windowMs = (): number => {
    const v = cfg.guard_timeout_ms;
    return typeof v === 'number' && v >= 0 ? Math.min(v, GUARD_MAX_MS) : GUARD_MAX_MS;
  };

  let pending: string[] = [];
  function flushPending(): void {
    if (pending.length === 0 || unassigned || !engine.hasPayload()) return;
    if (!identitySettled() && now() - startedAt < windowMs()) return;
    const keys = pending;
    pending = [];
    for (const k of keys) currentScope()?.track(k);
  }

  function onHostChange(): void {
    invalidate();
    if (host && !host.mayUseDevice() && host.inited()) sticky.clear();
    flushPending();
    tryGuard();
  }

  // ---- anti-flicker guard (ADR-0071 section 7.4) -------------------------------------------

  let guard: 'off' | 'active' | 'done' | 'timeout' = 'off';
  let guardTimer: unknown;
  let pollTimer: unknown;
  let style: HTMLStyleElement | undefined;
  let domListener = false;

  const exps = (): HTMLElement[] => Array.from(doc.querySelectorAll<HTMLElement>('[data-hx-exp]'));
  function guardedKeys(): Set<string> {
    return new Set(exps().map((el) => el.getAttribute('data-hx-exp') ?? ''));
  }

  function stopTimers(): void {
    if (guardTimer !== undefined) clearTimeout(guardTimer as ReturnType<typeof setTimeout>);
    if (pollTimer !== undefined) clearTimeout(pollTimer as ReturnType<typeof setTimeout>);
    guardTimer = undefined;
    pollTimer = undefined;
  }

  function startGuard(): void {
    guard = 'active';
    doc.documentElement.classList.add(GUARD_CLASS);
    style = doc.createElement('style');
    style.setAttribute('data-hx-flags', '');
    style.textContent = `html.${GUARD_CLASS} [data-hx-exp]{display:none!important}`;
    ((doc.head as HTMLElement | null) || doc.documentElement).appendChild(style);
    guardTimer = setTimeout(guardTimeout, windowMs());
    schedulePoll();
  }

  /** Polls for what has no event: the first-visit `_hx_id` that the tracker's first response sets. */
  function schedulePoll(): void {
    if (pollTimer !== undefined || disposed) return;
    if (guard !== 'active' && pending.length === 0) return;
    if (now() - startedAt >= windowMs() + POLL_MS) return;
    pollTimer = setTimeout(() => {
      pollTimer = undefined;
      invalidateIfIdsChanged();
      flushPending();
      tryGuard();
      schedulePoll();
    }, POLL_MS);
  }

  function invalidateIfIdsChanged(): void {
    // the scope key already covers ids; nothing to do but let the next call re-create the scope
  }

  function domParsed(): boolean {
    return doc.readyState !== 'loading';
  }

  function tryGuard(): void {
    if (guard !== 'active') return;
    if (!unassigned && !engine.hasPayload()) return;
    if (!unassigned && !identitySettled()) return;
    if (!domParsed()) {
      if (!domListener) {
        domListener = true;
        doc.addEventListener('DOMContentLoaded', onDomReady);
      }
      return;
    }
    resolveGuard();
  }

  function onDomReady(): void {
    doc.removeEventListener('DOMContentLoaded', onDomReady);
    domListener = false;
    tryGuard();
  }

  function endGuard(next: 'done' | 'timeout'): void {
    guard = next;
    stopTimers();
    doc.documentElement.classList.remove(GUARD_CLASS);
  }

  function resolveGuard(): void {
    endGuard('done');
    const byKey = new Map<string, HTMLElement[]>();
    for (const el of exps()) {
      const k = el.getAttribute('data-hx-exp') ?? '';
      byKey.set(k, [...(byKey.get(k) ?? []), el]);
    }
    for (const [key, els] of byKey) {
      // decide what can be shown first; an exposure is logged only for the enrolled variant that
      // is actually displayed (a forced variant or the control fallback never logs)
      const enrolled = silentScope()?.getVariant(key);
      let variant = enrolled ?? 'A';
      if (!els.some((el) => el.getAttribute('data-hx-variant') === variant)) variant = 'A';
      for (const el of els) el.hidden = el.getAttribute('data-hx-variant') !== variant;
      if (enrolled !== undefined && enrolled === variant) currentScope()?.track(key);
    }
  }

  function guardTimeout(): void {
    guardTimer = undefined;
    if (guard !== 'active') return;
    endGuard('timeout');
    counters.guardTimeouts += 1;
    doc.documentElement.classList.add(CONTROL_CLASS);
    if (style) {
      style.textContent += `html.${CONTROL_CLASS} [data-hx-exp]:not([data-hx-variant="A"]){display:none!important}`;
    }
    for (const el of exps()) el.hidden = el.getAttribute('data-hx-variant') !== 'A';
    if (domListener) {
      doc.removeEventListener('DOMContentLoaded', onDomReady);
      domListener = false;
    }
  }

  // ---- QA forcing (D10) -------------------------------------------------------------------

  function readCookie(name: string): string | undefined {
    let raw = '';
    try {
      raw = doc.cookie;
    } catch {
      return undefined;
    }
    for (const part of raw.split(';')) {
      const eq = part.indexOf('=');
      if (eq > 0 && part.slice(0, eq).trim() === name) return part.slice(eq + 1).trim();
    }
    return undefined;
  }

  function writeCookie(value: string, maxAge: number): void {
    try {
      doc.cookie = `${FORCE_COOKIE}=${value}; Max-Age=${String(maxAge)}; Path=/; SameSite=Lax${secure() ? '; Secure' : ''}`;
    } catch {
      /* ignore */
    }
  }

  function computeForced(): Record<string, string> {
    let fromCookieOrUrl: Record<string, string>;
    let param: string | null = null;
    try {
      param = new URLSearchParams(win.location.search).get('hx_force');
    } catch {
      param = null;
    }
    if (param !== null) {
      // the URL replaces the cookie, as the server helper does
      fromCookieOrUrl = parseForce(param);
      if (param.trim() === '') writeCookie('', 0);
      else if (Object.keys(fromCookieOrUrl).length > 0)
        writeCookie(encodeURIComponent(formatForce(fromCookieOrUrl)), 86_400);
    } else {
      const raw = readCookie(FORCE_COOKIE);
      let text = raw ?? '';
      try {
        text = decodeURIComponent(text);
      } catch {
        text = '';
      }
      fromCookieOrUrl = parseForce(text);
    }
    return { ...stringMap(cfg.forced), ...fromCookieOrUrl };
  }

  // ---- the page queue (template call before the module loads) -----------------------------

  function applyQueued(call: unknown): void {
    if (!Array.isArray(call)) return;
    const [method, arg] = call as unknown[];
    if (method === 'track' && typeof arg === 'string') api.track(arg);
    else if (method === 'setAttributes' && isObj(arg)) api.setAttributes(arg);
  }

  // ---- the api ----------------------------------------------------------------------------

  const api: FlagsApi = {
    ready: () => readyPromise,
    isOn(key) {
      return currentScope()?.isOn(key) ?? false;
    },
    getValue<T>(key: string, fallback: T): T {
      const s = currentScope();
      return s ? s.getValue(key, fallback) : fallback;
    },
    getVariant(experimentKey) {
      return currentScope()?.getVariant(experimentKey);
    },
    track(experimentKey) {
      if (unassigned) return;
      if (renderedUnenrolled && !(assigned && experimentKey in assigned)) return;
      const s = currentScope();
      if (!s || !identitySettled()) {
        // the payload or the visitor id is not in yet: log once they are
        if (!pending.includes(experimentKey)) pending.push(experimentKey);
        schedulePoll();
        if (s && now() - startedAt >= windowMs()) flushPending();
        return;
      }
      s.track(experimentKey);
    },
    setAttributes(next) {
      const clean: Record<string, unknown> = { ...attrs };
      for (const [k, v] of Object.entries(next)) if (!RESERVED.includes(k)) clean[k] = v;
      attrs = clean;
      invalidate();
    },
    stats() {
      return {
        ...engine.stats(),
        unassignedRender: unassigned,
        payloadVersion: engine.payloadVersion() ?? null,
        ...counters,
      };
    },
  };

  function setup(h: WebModuleHost): void {
    host = h;
    startedAt = now();
    const page = (win as unknown as { __hxf?: unknown }).__hxf;
    cfg = { ...(isObj(page) ? page : {}), ...config };
    unassigned = 'payload_version' in cfg && cfg.payload_version === null;
    attrs = {};
    for (const [k, v] of Object.entries(isObj(cfg.attributes) ? cfg.attributes : {})) {
      if (!RESERVED.includes(k)) attrs[k] = v;
    }
    if (isObj(cfg.assigned)) {
      assigned = stringMap(cfg.assigned);
      hintSource =
        typeof cfg.source === 'string' && SOURCES.includes(cfg.source) ? cfg.source : 'server';
    }
    renderedUnenrolled =
      cfg.enrolled === false && (cfg.source === 'server' || cfg.source === 'edge');
    forced = computeForced();
    startGuard();
    offChange = h.onChange(onHostChange);
    doc.addEventListener('visibilitychange', onVisibility);
    if (h.inited() && !h.mayUseDevice()) sticky.clear();

    const queued = (win as unknown as { hxfq?: unknown }).hxfq;
    (win as unknown as { hxfq?: unknown }).hxfq = {
      push(call: unknown): number {
        applyQueued(call);
        return 1;
      },
    };
    if (Array.isArray(queued)) for (const c of queued) applyQueued(c);

    if (unassigned) {
      started = true;
      readyResolve();
      tryGuard();
    } else {
      void load();
    }
  }

  let offChange: (() => void) | undefined;

  return {
    name: 'flags',
    api,
    setup,
    dispose() {
      disposed = true;
      stopTimers();
      clearRefresh();
      offChange?.();
      doc.removeEventListener('visibilitychange', onVisibility);
      doc.removeEventListener('DOMContentLoaded', onDomReady);
      doc.documentElement.classList.remove(GUARD_CLASS, CONTROL_CLASS);
      style?.remove();
    },
  };
}
