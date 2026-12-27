/** Test helpers (jsdom): a fake module host, a fake fetch and payload builders. Not shipped. */

import { FlagsEngine } from '@wrapt/flags-core';
import type { HostIds, JsonObject, WireConsent } from '@wrapt/analytics-core';
import type { WebModuleHost } from '@wrapt/analytics-web';

export const EXP_ID = '018f2b6c-1111-7000-8000-000000000001';
export const CLIENT_KEY = 'sdk-web-example';
export const FLAGS_HOST = 'https://flags.example/flags/v1';

export function rule(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    key: 'AB-1',
    seed: '0123456789abcdef',
    hashVersion: 2,
    hashAttribute: 'visitor_id',
    variations: [false, true],
    weights: [0.5, 0.5],
    coverage: 1,
    meta: [{ key: 'A' }, { key: 'B' }],
    ...over,
  };
}

export function payload(
  over: {
    version?: string;
    rules?: Record<string, unknown>[];
    features?: Record<string, unknown>;
    experiments?: Record<string, unknown>;
  } = {},
): { payload_version: string } & Record<string, unknown> {
  return {
    format: 1,
    client_key: CLIENT_KEY,
    kind: 'browser',
    payload_version: over.version ?? '17',
    features: over.features ?? {
      'new-checkout': { defaultValue: false, rules: over.rules ?? [rule()] },
    },
    experiments: over.experiments ?? { 'AB-1': { id: EXP_ID, unit_type: 'visitor', phase: 2 } },
  };
}

/** A kill switch: a force rule ahead of the experiment (ADR-0071 section 5). */
export function killed(version: string): ReturnType<typeof payload> {
  return payload({ version, rules: [{ force: false }, rule()] });
}

export interface HostState {
  inited: boolean;
  mayUseDevice: boolean;
  ids: HostIds;
}

export interface FakeHost {
  host: WebModuleHost;
  state: HostState;
  tracked: { event: string; props: JsonObject | undefined }[];
  /** Exposure properties logged so far. */
  exposures(): JsonObject[];
  /** Changes the state and fires onChange, like identity and consent changes do. */
  change(patch: Partial<HostState>): void;
  /** Changes the state without telling the module (a cookie that appears by itself). */
  quiet(patch: Partial<HostState>): void;
}

export function fakeHost(initial: Partial<HostState> = {}): FakeHost {
  const state: HostState = {
    inited: true,
    mayUseDevice: true,
    ids: { anonymousId: '018f2b6c-0000-7000-8000-000000000004', groups: {} },
    ...initial,
  };
  const listeners = new Set<() => void>();
  const tracked: FakeHost['tracked'] = [];
  const consent: WireConsent = { analytics: 'not_required' } as WireConsent;
  const host = {
    ids: () => ({ ...state.ids, groups: { ...state.ids.groups } }),
    consent: () => consent,
    mode: () => 'full' as const,
    mayUseDevice: () => state.mayUseDevice,
    track: (event: string, props?: JsonObject) => {
      tracked.push({ event, props });
    },
    onChange: (cb: () => void) => {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    inited: () => state.inited,
    policyVersion: () => 1,
    identify: () => undefined,
    send: () => undefined,
  } as unknown as WebModuleHost;
  return {
    host,
    state,
    tracked,
    exposures: () =>
      tracked.filter((t) => t.event === 'experiment_exposure').map((t) => t.props ?? {}),
    change(patch) {
      Object.assign(state, patch);
      for (const l of [...listeners]) l();
    },
    quiet(patch) {
      Object.assign(state, patch);
    },
  };
}

export type Route = {
  status?: number;
  body?: unknown;
  throws?: boolean;
  /** Headers are withheld until it settles (or the request is aborted). */
  hold?: Promise<void>;
  /** Headers arrive, the body read stalls until it settles (or the request is aborted). */
  holdBody?: Promise<void>;
};

const abortError = (): Error => Object.assign(new Error('aborted'), { name: 'AbortError' });

/** Settles with `p`, or rejects when `signal` aborts first. */
function untilAborted(p: Promise<void>, signal: AbortSignal | null | undefined): Promise<void> {
  if (!signal) return p;
  return new Promise<void>((resolve, reject) => {
    if (signal.aborted) {
      reject(abortError());
      return;
    }
    signal.addEventListener('abort', () => {
      reject(abortError());
    });
    p.then(resolve, reject);
  });
}

export interface FakeFetch {
  fetch: typeof fetch;
  calls: { url: string; init: RequestInit | undefined }[];
  /** Serves `body` (an object) or a status at `url` until replaced. */
  set(url: string, route: Route): void;
  urls(): string[];
}

export function fakeFetch(routes: Record<string, Route> = {}): FakeFetch {
  const table = new Map(Object.entries(routes));
  const calls: FakeFetch['calls'] = [];
  const impl = async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
    calls.push({ url, init });
    const route = table.get(url) ?? { status: 404 };
    if (route.hold) await untilAborted(route.hold, init?.signal);
    if (route.throws) throw new TypeError('network');
    const status = route.status ?? 200;
    return {
      ok: status >= 200 && status < 300,
      status,
      json: async () => {
        if (route.holdBody) await untilAborted(route.holdBody, init?.signal);
        return route.body;
      },
    } as unknown as Response;
  };
  return {
    fetch: impl,
    calls,
    set: (url, route) => {
      table.set(url, route);
    },
    urls: () => calls.map((c) => c.url),
  };
}

export const latestUrl = (key = CLIENT_KEY): string => `${FLAGS_HOST}/${key}.json`;
export const versionUrl = (v: string, key = CLIENT_KEY): string => `${FLAGS_HOST}/${key}/${v}.json`;

/** Flushes promise callbacks (fake timers do not run them). */
export async function settle(times = 5): Promise<void> {
  for (let i = 0; i < times; i++) await Promise.resolve();
}

/** A UUIDv7-shaped visitor id that the payload's first experiment assigns to `variant`. */
export function idIn(
  p: Record<string, unknown>,
  variant: string,
  experiment = 'AB-1',
  from = 0,
): string {
  const engine = new FlagsEngine({ sdk: 't', sdkVersion: '0', onExposure: () => undefined });
  engine.setPayload(p);
  for (let i = from; i < from + 2000; i++) {
    const id = `018f2b6c-0000-7000-8000-${String(i).padStart(12, '0')}`;
    if (
      engine
        .scope({ ids: { visitorId: id }, tracking: false, source: 'browser' })
        .getVariant(experiment) === variant
    )
      return id;
  }
  throw new Error('no id found for ' + variant);
}
