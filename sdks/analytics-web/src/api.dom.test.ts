import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Message } from '@wrapt/analytics-core';
import { installGlobal, type HxWindow } from './bootstrap.ts';
import { createTracker as createEsm } from './index.ts';
import { makeRig, type Rig } from './testing.ts';
import type { WebModule, WebModuleHost } from './types.ts';

const A = '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b';
const full = { mode: 'full', version: 1 } as const;
let rig: Rig;

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-10-26T10:00:00Z'));
});
afterEach(() => {
  rig.dispose();
  vi.useRealTimers();
  document.head.innerHTML = '';
  delete (window as unknown as HxWindow).hx;
  delete (window as unknown as HxWindow).hxq;
});

describe('policy precedence', () => {
  it('init({policy}) beats self.__hxp', async () => {
    rig = makeRig({ policy: { mode: 'consent_required', version: 1 }, init: false });
    rig.hx.init({ key: 'k', policy: { mode: 'full', version: 7 } });
    await rig.hx.flush();
    expect(rig.messages()[0]?.context.consent).toMatchObject({ analytics: 'not_required' });
  });

  it('ignores a malformed policy and fails closed', async () => {
    rig = makeRig({ init: false });
    (window as unknown as { __hxp?: unknown }).__hxp = { mode: 'everything', version: 'x' };
    rig.hx.init({ key: 'k' });
    await rig.hx.flush();
    expect(rig.sent).toHaveLength(0);
  });
});

describe('init guards', () => {
  it('warns on a second init, on a missing key and on calls before init', () => {
    rig = makeRig({ policy: full, init: false });
    rig.hx.track('early');
    rig.hx.init({ key: '' });
    rig.hx.init({ key: 'k' });
    rig.hx.init({ key: 'k' });
    expect(rig.console.warn.flat().join('\n')).toMatch(/before init/);
    expect(rig.console.warn.flat().join('\n')).toMatch(/requires a key/);
    expect(rig.console.warn.flat().join('\n')).toMatch(/twice/);
  });
});

describe('debug', () => {
  it('warns about names that break PA-FR-07 but still sends them', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: A } });
    rig.hx.debug(true);
    rig.hx.track('$mystery');
    rig.hx.track('CamelCase');
    rig.hx.track('$click');
    rig.hx.track('ok_name');
    await rig.hx.flush();
    const warns = rig.console.warn.flat().join('\n');
    expect(warns).toContain('$mystery');
    expect(warns).toContain('CamelCase');
    expect(warns).not.toContain('$click');
    expect(warns).not.toContain('ok_name');
    expect(rig.messages().map((m) => m.event)).toEqual(
      expect.arrayContaining(['$mystery', 'CamelCase', '$click', 'ok_name']),
    );
  });

  it('logs messages and transport results', async () => {
    rig = makeRig({ policy: full });
    rig.hx.debug(true);
    rig.hx.track('x');
    await Promise.resolve();
    const out = rig.console.debug.map((l) => l.join(' ')).join('\n');
    expect(out).toContain('track');
    expect(out).toContain('POST');
    expect(out).toContain('202');
  });

  it('is silent otherwise', async () => {
    rig = makeRig({ policy: full });
    rig.hx.track('x');
    await rig.hx.flush();
    expect(rig.console.debug).toHaveLength(0);
  });
});

describe('modules', () => {
  const probe = (): { module: WebModule; host: () => WebModuleHost; changes: () => number } => {
    let h: WebModuleHost | undefined;
    let n = 0;
    return {
      module: {
        name: 'probe',
        setup(host) {
          h = host;
          host.onChange(() => {
            n += 1;
          });
        },
      },
      host: () => h as WebModuleHost,
      changes: () => n,
    };
  };

  it('use() hands the module a host with ids, consent, mode, mayUseDevice, track and onChange', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: A } });
    const p = probe();
    rig.hx.use(p.module);
    const host = p.host();
    expect(host.mode()).toBe('full');
    expect(host.mayUseDevice()).toBe(true);
    expect(host.consent().analytics).toBe('not_required');
    expect(host.ids()).toEqual({ anonymousId: A, groups: {} });
    rig.hx.identify('u1');
    rig.hx.group('account', 'acme');
    expect(host.ids()).toEqual({
      anonymousId: A,
      userId: 'u1',
      groupId: 'acme',
      groups: { account: 'acme' },
    });
    rig.hx.consent({ ad_storage: true });
    expect(p.changes()).toBe(3);
    host.track('from_module', { a: 1 });
    await rig.hx.flush();
    expect(rig.messages().at(-1)).toMatchObject({
      event: 'from_module',
      properties: { a: 1 },
      userId: 'u1',
    });
  });

  it('host.send queues outside the gate with the caller-supplied identity and consent', async () => {
    rig = makeRig({ policy: { mode: 'consent_required', version: 1 } });
    const p = probe();
    rig.hx.use(p.module);
    p.host().send('identify', {
      anonymousId: 'per-submission-id',
      traits: { email: 'jane@acme.example' },
      consent: {
        analytics: 'granted',
        basis: 'form',
        ad_storage: 'denied',
        ad_user_data: 'denied',
        ad_personalization: 'denied',
      },
    });
    await rig.hx.flush();
    expect(rig.sent).toHaveLength(1);
    const [m] = rig.messages() as [Message];
    expect(m).toMatchObject({ type: 'identify', anonymousId: 'per-submission-id' });
    expect(m.context.consent).toMatchObject({ analytics: 'granted', basis: 'form' });
    expect(m.context.page).toBeDefined();
    expect(localStorage.getItem('_hx_q')).toBeNull();
  });

  it('injects the module scripts once in the IIFE build and not in app mode or ESM', () => {
    rig = makeRig({ policy: full, env: { loadModules: true }, init: { apiHost: '/_hx' } });
    const srcs = [...document.querySelectorAll('script')].map((s) => s.getAttribute('src'));
    expect(srcs.sort()).toEqual(['/_hx/a.js', '/_hx/f.js']);
    expect([...document.querySelectorAll('script')].every((s) => s.async)).toBe(true);
    rig.dispose();
    document.head.innerHTML = '';

    rig = makeRig({ policy: full, env: { loadModules: true }, init: { mode: 'app' } });
    expect(document.querySelectorAll('script')).toHaveLength(0);
    rig.dispose();

    rig = makeRig({
      policy: full,
      env: { loadModules: true },
      init: { mode: 'app', autocapture: true },
    });
    expect([...document.querySelectorAll('script')].map((s) => s.getAttribute('src'))).toEqual([
      '/_hx/a.js',
    ]);
    rig.dispose();
    document.head.innerHTML = '';

    rig = makeRig({
      policy: full,
      env: { loadModules: true },
      init: { autocapture: false, forms: false },
    });
    expect(document.querySelectorAll('script')).toHaveLength(0);
    rig.dispose();

    rig = makeRig({ policy: full, env: { loadModules: false } });
    expect(document.querySelectorAll('script')).toHaveLength(0);
  });

  it('the ESM entry does not inject by default', () => {
    rig = makeRig({ policy: full, init: false });
    const esm = createEsm({ ...rig.env });
    esm.init({ key: 'k' });
    expect(document.querySelectorAll('script')).toHaveLength(0);
    esm.destroy();
  });
});

describe('global install (IIFE entry)', () => {
  it('replays the hxq stub, auto-inits from data-* attributes and keeps accepting pushes', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: A }, init: false });
    const w = window as unknown as HxWindow;
    w.hxq = [
      ['track', 'queued_before_load', { n: 1 }],
      ['identify', 'u1'],
    ];
    const script = document.createElement('script');
    script.setAttribute('data-key', 'pk_attr');
    script.setAttribute('data-mode', 'app');
    script.setAttribute('data-api-host', '/proxy/_hx');
    const hx = installGlobal(rig.env, script);
    expect(w.hx).toBe(hx);
    w.hxq.push(['track', 'pushed_after']);
    await hx.flush();
    expect(rig.sent[0]?.url).toBe('/proxy/_hx/e');
    expect(rig.sent[0]?.body.writeKey).toBe('pk_attr');
    const names = rig.messages().map((m) => m.event ?? m.type);
    expect(names).toEqual(['page', 'queued_before_load', 'identify', 'pushed_after']);
    expect(rig.messages()[0]?.context.harness?.source).toBe('app');
    hx.destroy();
  });

  it('works without data-key: the stub can init', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: A }, init: false });
    const w = window as unknown as HxWindow;
    w.hxq = [['init', { key: 'pk_stub' }]];
    const hx = installGlobal(rig.env, null);
    await hx.flush();
    expect(rig.sent[0]?.body.writeKey).toBe('pk_stub');
    hx.destroy();
  });
});
