/** Test helpers (jsdom): fake fetch/beacon, cookie spy, environment builder. Not shipped. */

import { webcrypto } from 'node:crypto';
import type { Message } from '@wrapt/analytics-core';
import { resolveEnv, type Env } from './env.ts';
import { createTracker } from './tracker.ts';
import type { Hx } from './types.ts';

export interface Sent {
  via: 'fetch' | 'beacon';
  url: string;
  init: RequestInit | undefined;
  raw: string;
  body: { writeKey: string; sentAt: string; batch: Message[] };
  keepalive: boolean;
}

export interface Rig {
  hx: Hx;
  env: Env;
  sent: Sent[];
  /** All messages received so far, in order. */
  messages: () => Message[];
  console: { debug: string[][]; warn: string[][] };
  respond: {
    next: (number | { status: number; headers?: Record<string, string> })[];
    fallback: number;
  };
  beacon: { result: boolean };
  cookieWrites: string[];
  cookieReads: () => number;
  dispose: () => void;
}

export function clearCookies(): void {
  for (const part of document.cookie.split(';')) {
    const name = part.split('=')[0]?.trim();
    if (name) document.cookie = `${name}=; Max-Age=0; Path=/`;
  }
}

export function setUrl(url: string): void {
  window.history.replaceState(null, '', url);
}

export interface RigOptions {
  policy?: { mode: 'consent_required' | 'exempt_measurement' | 'full'; version: number } | 'none';
  cookies?: Record<string, string>;
  url?: string;
  gpc?: boolean;
  webdriver?: boolean;
  beacon?: boolean;
  env?: Partial<Env>;
  init?: boolean | Record<string, unknown>;
}

export function makeRig(o: RigOptions = {}): Rig {
  clearCookies();
  localStorage.clear();
  setUrl(o.url ?? '/');
  delete (window as unknown as { __hxp?: unknown }).__hxp;
  const cookieWrites: string[] = [];
  let reads = 0;
  const proto = Object.getOwnPropertyDescriptor(Document.prototype, 'cookie');
  if (!proto?.get || !proto.set) throw new Error('no cookie accessor');
  const get = proto.get.bind(document) as () => string;
  const set = proto.set.bind(document) as (v: string) => void;
  Object.defineProperty(document, 'cookie', {
    configurable: true,
    get() {
      reads += 1;
      return get();
    },
    set(v: string) {
      cookieWrites.push(v);
      set(v);
    },
  });
  for (const [k, v] of Object.entries(o.cookies ?? {})) set(`${k}=${v}; Path=/`);
  Object.defineProperty(navigator, 'globalPrivacyControl', {
    configurable: true,
    value: o.gpc === true,
  });
  Object.defineProperty(navigator, 'webdriver', {
    configurable: true,
    value: o.webdriver === true,
  });

  const sent: Sent[] = [];
  const respond: Rig['respond'] = { next: [], fallback: 202 };
  const beacon = { result: o.beacon ?? true };
  const con = { debug: [] as string[][], warn: [] as string[][] };
  const fakeFetch = (url: string, init?: RequestInit): Promise<Response> => {
    const raw = init?.body as string;
    sent.push({
      via: 'fetch',
      url,
      init,
      raw,
      body: JSON.parse(raw) as Sent['body'],
      keepalive: init?.keepalive === true,
    });
    const r = respond.next.shift() ?? respond.fallback;
    const status = typeof r === 'number' ? r : r.status;
    const headers = typeof r === 'number' ? {} : (r.headers ?? {});
    if (status === 0) return Promise.reject(new TypeError('network'));
    return Promise.resolve({
      status,
      headers: { get: (k: string) => headers[k] ?? null },
    } as unknown as Response);
  };
  const fakeBeacon = (url: string, data: string): boolean => {
    if (beacon.result) {
      sent.push({
        via: 'beacon',
        url,
        init: undefined,
        raw: data,
        body: JSON.parse(data) as Sent['body'],
        keepalive: false,
      });
    }
    return beacon.result;
  };
  const env = resolveEnv({
    fetch: fakeFetch as unknown as typeof fetch,
    sendBeacon: fakeBeacon,
    subtle: webcrypto.subtle as unknown as SubtleCrypto,
    loadModules: false,
    console: {
      debug: (...a: unknown[]) => con.debug.push(a.map(String)),
      warn: (...a: unknown[]) => con.warn.push(a.map(String)),
    },
    ...o.env,
  });
  const hx = createTracker(env);
  if (o.policy && o.policy !== 'none') {
    (window as unknown as { __hxp?: unknown }).__hxp = o.policy;
  }
  const rig: Rig = {
    hx,
    env,
    sent,
    messages: () => sent.flatMap((s) => s.body.batch),
    console: con,
    respond,
    beacon,
    cookieWrites,
    cookieReads: () => reads,
    dispose: () => {
      hx.destroy();
      delete (document as unknown as { cookie?: string }).cookie;
      delete (window as unknown as { __hxp?: unknown }).__hxp;
    },
  };
  if (o.init !== false) {
    hx.init({ key: 'pk_test_example', ...(typeof o.init === 'object' ? o.init : {}) });
  }
  return rig;
}
