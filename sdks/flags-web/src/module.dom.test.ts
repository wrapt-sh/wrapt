import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFlagsModule, type FlagsConfig, type FlagsModule } from './module.ts';
import {
  CLIENT_KEY,
  EXP_ID,
  FLAGS_HOST,
  fakeFetch,
  fakeHost,
  idIn,
  killed,
  latestUrl,
  payload,
  rule,
  settle,
  versionUrl,
  type FakeFetch,
  type FakeHost,
  type Route,
} from './testing.ts';

const modules: FlagsModule[] = [];
const base = { client_key: CLIENT_KEY, flags_host: FLAGS_HOST };

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-10-27T10:00:00Z'));
});
afterEach(() => {
  for (const m of modules.splice(0)) m.dispose();
  vi.useRealTimers();
  clearCookies();
  window.history.replaceState(null, '', '/');
  setVisibility('visible');
  document.documentElement.className = '';
  document.head.innerHTML = '';
  document.body.innerHTML = '';
  delete (window as unknown as Record<string, unknown>).hxfq;
});

function clearCookies(): void {
  for (const part of document.cookie.split(';')) {
    const name = part.split('=')[0]?.trim();
    if (name) document.cookie = `${name}=; Max-Age=0; Path=/`;
  }
}

function setVisibility(state: 'visible' | 'hidden'): void {
  Object.defineProperty(document, 'visibilityState', { configurable: true, value: state });
  document.dispatchEvent(new Event('visibilitychange'));
}

interface Rig {
  mod: FlagsModule;
  api: FlagsModule['api'];
  host: FakeHost;
  ff: FakeFetch;
}

function make(
  config: FlagsConfig = {},
  o: { host?: FakeHost; routes?: Record<string, Route> } = {},
): Rig {
  const host = o.host ?? fakeHost();
  const ff = fakeFetch(o.routes);
  const mod = createFlagsModule(config, { fetch: ff.fetch });
  modules.push(mod);
  mod.setup(host.host);
  return { mod, api: mod.api, host, ff };
}

describe('payload loading (D5)', () => {
  it('uses an inline payload without fetching', async () => {
    const { api, ff } = make({ ...base, payload: payload(), poll_interval_ms: 0 });
    await api.ready();
    expect(ff.calls).toHaveLength(0);
    expect(api.getVariant('AB-1')).toMatch(/^[AB]$/);
  });

  it('fetches the immutable versioned object when the bootstrap names a version', async () => {
    const p = payload({ version: '17' });
    const { api, ff } = make(
      { ...base, payload_version: '17', poll_interval_ms: 0 },
      { routes: { [versionUrl('17')]: { body: p } } },
    );
    await api.ready();
    expect(ff.urls()).toEqual([versionUrl('17')]);
    expect(api.getVariant('AB-1')).toMatch(/^[AB]$/);
  });

  it('fetches the latest object with cache: no-cache when there is no bootstrap version', async () => {
    const { api, ff } = make(
      { ...base, poll_interval_ms: 0 },
      { routes: { [latestUrl()]: { body: payload() } } },
    );
    await api.ready();
    expect(ff.urls()).toEqual([latestUrl()]);
    expect(ff.calls[0]?.init?.cache).toBe('no-cache');
  });

  it('ready() resolves after a failed first fetch; calls return the fallback and the error is counted', async () => {
    const { api } = make(
      { ...base, poll_interval_ms: 0 },
      { routes: { [latestUrl()]: { status: 500 } } },
    );
    await api.ready();
    expect(api.isOn('new-checkout')).toBe(false);
    expect(api.getValue('new-checkout', 'dflt')).toBe('dflt');
    expect(api.getVariant('AB-1')).toBeUndefined();
    expect(api.stats().fetchErrors).toBe(1);
  });

  it('survives a network error and a payload that is not valid, keeping the fallback', async () => {
    const a = make(
      { ...base, poll_interval_ms: 0 },
      { routes: { [latestUrl()]: { throws: true } } },
    );
    await a.api.ready();
    expect(a.api.stats().fetchErrors).toBe(1);
    const b = make(
      { ...base, poll_interval_ms: 0 },
      { routes: { [latestUrl()]: { body: { format: 9 } } } },
    );
    await b.api.ready();
    expect(b.api.stats().payloadErrors).toBe(1);
    expect(b.api.isOn('new-checkout')).toBe(false);
  });

  it('merges self.__hxf with the explicit config, which wins', async () => {
    (window as unknown as Record<string, unknown>).__hxf = {
      ...base,
      payload: payload(),
      poll_interval_ms: 0,
      attributes: { plan: 'free' },
    };
    const { api, ff } = make({ attributes: { plan: 'pro' } });
    await api.ready();
    expect(ff.calls).toHaveLength(0);
    expect(api.getVariant('AB-1')).toMatch(/^[AB]$/);
    delete (window as unknown as Record<string, unknown>).__hxf;
  });
});

describe('enrolment follows device use and the visitor id', () => {
  const p = payload();
  it('no visitor id: not enrolled, control, zero exposures', async () => {
    const host = fakeHost({ mayUseDevice: false, ids: { groups: {} } });
    const { api } = make({ payload: p, poll_interval_ms: 0 }, { host });
    await api.ready();
    expect(api.getVariant('AB-1')).toBeUndefined();
    expect(api.isOn('new-checkout')).toBe(false);
    api.track('AB-1');
    expect(host.exposures()).toEqual([]);
    expect(api.stats().missingHashAttribute).toBeGreaterThan(0);
  });

  it('an id that appears later (identity change) enrols from then on', () => {
    const host = fakeHost({ mayUseDevice: false, ids: { groups: {} } });
    const { api } = make({ payload: p, poll_interval_ms: 0 }, { host });
    expect(api.getVariant('AB-1')).toBeUndefined();
    const id = idIn(p, 'B');
    host.change({ mayUseDevice: true, ids: { anonymousId: id, groups: {} } });
    expect(api.getVariant('AB-1')).toBe('B');
    expect(host.exposures()).toHaveLength(1);
    expect(host.exposures()[0]).toMatchObject({ unit_id: id, variation_key: 'B' });
  });

  it('an id that appears without an event is picked up on the next call', () => {
    const host = fakeHost({ ids: { groups: {} } });
    const { api } = make({ payload: p, poll_interval_ms: 0 }, { host });
    expect(api.getVariant('AB-1')).toBeUndefined();
    host.quiet({ ids: { anonymousId: idIn(p, 'A'), groups: {} } });
    expect(api.getVariant('AB-1')).toBe('A');
  });

  it('withdrawal (no more id) returns to the control and logs nothing more', () => {
    const id = idIn(p, 'B');
    const host = fakeHost({ ids: { anonymousId: id, groups: {} } });
    const { api } = make({ payload: p, poll_interval_ms: 0 }, { host });
    expect(api.getVariant('AB-1')).toBe('B');
    host.change({ mayUseDevice: false, ids: { groups: {} } });
    expect(api.getVariant('AB-1')).toBeUndefined();
    expect(host.exposures()).toHaveLength(1);
  });

  it('user and account units come from the host ids', () => {
    const rules = [
      rule({ key: 'AB-1', hashAttribute: 'user_id' }),
      rule({ key: 'AB-2', hashAttribute: 'account_id', seed: 'fedcba9876543210' }),
    ];
    const pp = payload({
      features: {
        'f-user': { defaultValue: false, rules: [rules[0]] },
        'f-account': { defaultValue: false, rules: [rules[1]] },
      },
      experiments: {
        'AB-1': { id: EXP_ID, unit_type: 'user', phase: 1 },
        'AB-2': { id: EXP_ID, unit_type: 'account', phase: 1 },
      },
    });
    const host = fakeHost({ ids: { groups: {} } });
    const { api } = make({ payload: pp, poll_interval_ms: 0 }, { host });
    expect(api.getVariant('AB-1')).toBeUndefined();
    host.change({ ids: { userId: 'u-1', groupId: 'acme', groups: { account: 'acme' } } });
    expect(api.getVariant('AB-1')).toMatch(/^[AB]$/);
    expect(api.getVariant('AB-2')).toMatch(/^[AB]$/);
    const units = host.exposures().map((e) => [e.unit_type, e.unit_id]);
    expect(units).toEqual([
      ['user', 'u-1'],
      ['account', 'acme'],
    ]);
  });

  it('attributes: bootstrap and setAttributes feed conditions; unit attributes are never taken', () => {
    const pp = payload({ rules: [rule({ condition: { plan: 'pro' } })] });
    const id = idIn(payload(), 'B');
    const host = fakeHost({ ids: { anonymousId: id, groups: {} } });
    const { api } = make(
      { payload: pp, poll_interval_ms: 0, attributes: { plan: 'free', visitor_id: 'forged' } },
      { host },
    );
    expect(api.getVariant('AB-1')).toBeUndefined(); // condition miss
    api.setAttributes({ plan: 'pro', user_id: 'forged', account_id: 'forged' });
    expect(api.getVariant('AB-1')).toBe('B');
    expect(host.exposures()[0]).toMatchObject({ unit_id: id });
  });
});

describe('hand-off (ADR-0071 7.2-7.3)', () => {
  const p = payload({ version: '17' });
  const idA = idIn(p, 'A');

  function handoff(assigned: Record<string, string>, extra: FlagsConfig = {}) {
    const host = fakeHost({ ids: { anonymousId: idA, groups: {} } });
    return make(
      {
        ...base,
        payload_version: '17',
        assigned,
        source: 'server',
        poll_interval_ms: 0,
        ...extra,
      },
      { host, routes: { [versionUrl('17')]: { body: p } } },
    );
  }

  it('a matching hint logs the variant with the bootstrap source', async () => {
    const r = handoff({ 'AB-1': 'A' });
    await r.api.ready();
    r.api.track('AB-1');
    expect(r.host.exposures()).toHaveLength(1);
    expect(r.host.exposures()[0]).toMatchObject({
      variation_key: 'A',
      source: 'server',
      sdk: 'flags-web',
    });
    expect(r.host.exposures()[0]).not.toHaveProperty('handoff_mismatch');
  });

  it('a mismatch logs the hinted variant with handoff_mismatch and counts it', async () => {
    const r = handoff({ 'AB-1': 'B' });
    await r.api.ready();
    expect(r.api.isOn('new-checkout')).toBe(false); // the browser evaluates A
    r.api.track('AB-1');
    expect(r.host.exposures()).toHaveLength(1);
    expect(r.host.exposures()[0]).toMatchObject({
      variation_key: 'B',
      source: 'server',
      handoff_mismatch: true,
    });
    expect(r.api.stats().handoffMismatch).toBe(1);
  });

  it('an experiment outside the hint is logged with source browser', async () => {
    const r = handoff({});
    await r.api.ready();
    r.api.track('AB-1');
    expect(r.host.exposures()[0]).toMatchObject({ source: 'browser' });
  });

  it('bootstrap forced suppresses both the ordinary and the mismatch exposure (M2)', async () => {
    const r = handoff({ 'AB-1': 'B' }, { forced: { 'AB-1': 'B' } });
    await r.api.ready();
    expect(r.api.getVariant('AB-1')).toBe('B');
    r.api.track('AB-1');
    expect(r.host.exposures()).toEqual([]);
    const r2 = handoff({ 'AB-1': 'A' }, { forced: { 'AB-1': 'A' } });
    await r2.api.ready();
    r2.api.track('AB-1');
    expect(r2.host.exposures()).toEqual([]);
  });

  it('the hint is not used for sticky bucketing: no _hx_sb_ cookie is written', async () => {
    const r = handoff({ 'AB-1': 'A' });
    await r.api.ready();
    r.api.track('AB-1');
    expect(document.cookie).not.toContain('_hx_sb_');
  });

  it('a track() queued before the payload arrives logs once the payload is in', async () => {
    const host = fakeHost({ ids: { anonymousId: idA, groups: {} } });
    const { api } = make(
      {
        ...base,
        payload_version: '17',
        assigned: { 'AB-1': 'A' },
        source: 'server',
        poll_interval_ms: 0,
      },
      { host, routes: { [versionUrl('17')]: { body: p } } },
    );
    api.track('AB-1'); // the module is still loading
    expect(host.exposures()).toEqual([]);
    await api.ready();
    expect(host.exposures()).toHaveLength(1);
  });
});

describe('unassigned render (M1)', () => {
  const p = payload({ version: '17' });
  it('payload_version null: every call returns the fallback, no exposure, even after a refresh', async () => {
    const host = fakeHost({ ids: { anonymousId: idIn(p, 'B'), groups: {} } });
    const { api, ff } = make(
      { ...base, payload_version: null, source: 'server', assigned: {} },
      { host, routes: { [latestUrl()]: { body: p }, [versionUrl('17')]: { body: p } } },
    );
    await api.ready();
    await vi.advanceTimersByTimeAsync(120_000);
    expect(api.isOn('new-checkout')).toBe(false);
    expect(api.getValue('new-checkout', 'dflt')).toBe('dflt');
    expect(api.getVariant('AB-1')).toBeUndefined();
    api.track('AB-1');
    expect(host.exposures()).toEqual([]);
    expect(api.stats().unassignedRender).toBe(true);
    expect(ff.calls.length).toBeLessThanOrEqual(1);
  });

  it('a bootstrap without the payload_version key is a normal render', async () => {
    const { api } = make(
      { ...base, poll_interval_ms: 0 },
      { routes: { [latestUrl()]: { body: p } } },
    );
    await api.ready();
    expect(api.stats().unassignedRender).toBe(false);
  });
});

describe('refresh (B1)', () => {
  const v17 = payload({ version: '17' });
  const idB = idIn(v17, 'B');

  function open(extra: FlagsConfig = {}) {
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    return make(
      { ...base, payload_version: '17', assigned: { 'AB-1': 'B' }, source: 'server', ...extra },
      {
        host,
        routes: { [versionUrl('17')]: { body: v17 }, [latestUrl()]: { body: v17 } },
      },
    );
  }

  it('re-fetches the latest object every 30 s while visible; a kill switch changes the next isOn', async () => {
    const r = open();
    await r.api.ready();
    expect(r.api.isOn('new-checkout')).toBe(true);
    expect(r.host.exposures()).toHaveLength(1);
    r.ff.set(latestUrl(), { body: killed('18') });
    await vi.advanceTimersByTimeAsync(29_000);
    expect(r.ff.urls()).toEqual([versionUrl('17')]);
    expect(r.api.isOn('new-checkout')).toBe(true);
    await vi.advanceTimersByTimeAsync(1_500);
    expect(r.ff.urls()).toEqual([versionUrl('17'), latestUrl()]);
    expect(r.ff.calls[1]?.init?.cache).toBe('no-cache');
    expect(r.api.isOn('new-checkout')).toBe(false);
    expect(r.host.exposures()).toHaveLength(1); // exposures already sent stay
    expect(r.api.stats().refreshes).toBe(1);
    await vi.advanceTimersByTimeAsync(30_000);
    expect(r.ff.urls()).toHaveLength(3);
  });

  it('the hint stops applying once the payload version changes', async () => {
    const r = open();
    await r.api.ready();
    // version 18 has a different seed, so this visitor may move; the hint must not drag it back
    const v18 = payload({ version: '18', rules: [rule({ seed: 'aaaaaaaaaaaaaaaa' })] });
    const idHint = idIn(v18, 'A', 'AB-1', 0);
    r.host.change({ ids: { anonymousId: idHint, groups: {} } });
    // while version 17 is the evaluation payload, the hint applies (B mismatches the evaluated one)
    r.api.track('AB-1');
    const first = r.host.exposures().at(-1);
    expect(first).toMatchObject({ source: 'server' });
    r.ff.set(latestUrl(), { body: v18 });
    await vi.advanceTimersByTimeAsync(30_500);
    r.api.track('AB-1');
    const last = r.host.exposures().at(-1);
    expect(last).toMatchObject({ variation_key: 'A', source: 'browser' });
    expect(last).not.toHaveProperty('handoff_mismatch');
  });

  it('is paused while hidden and fetches at once on becoming visible when the last fetch is stale', async () => {
    const r = open();
    await r.api.ready();
    setVisibility('hidden');
    await vi.advanceTimersByTimeAsync(120_000);
    expect(r.ff.urls()).toEqual([versionUrl('17')]);
    setVisibility('visible');
    await vi.advanceTimersByTimeAsync(0);
    expect(r.ff.urls()).toEqual([versionUrl('17'), latestUrl()]);
  });

  it('on becoming visible it waits for the rest of the interval when the last fetch is recent', async () => {
    const r = open();
    await r.api.ready();
    await vi.advanceTimersByTimeAsync(10_000);
    setVisibility('hidden');
    setVisibility('visible');
    await vi.advanceTimersByTimeAsync(5_000);
    expect(r.ff.urls()).toEqual([versionUrl('17')]);
    await vi.advanceTimersByTimeAsync(16_000);
    expect(r.ff.urls()).toEqual([versionUrl('17'), latestUrl()]);
  });

  it('poll_interval_ms is configurable and 0 disables the refresh', async () => {
    const fast = open({ poll_interval_ms: 1000 });
    await fast.api.ready();
    await vi.advanceTimersByTimeAsync(3_100);
    expect(fast.ff.urls().filter((u) => u === latestUrl())).toHaveLength(3);
    const off = open({ poll_interval_ms: 0 });
    await off.api.ready();
    await vi.advanceTimersByTimeAsync(300_000);
    expect(off.ff.urls()).toEqual([versionUrl('17')]);
  });

  it('keeps the last good payload when a refresh fails or returns garbage', async () => {
    const r = open();
    await r.api.ready();
    r.ff.set(latestUrl(), { status: 503 });
    await vi.advanceTimersByTimeAsync(30_500);
    expect(r.api.isOn('new-checkout')).toBe(true);
    expect(r.api.stats().fetchErrors).toBe(1);
    r.ff.set(latestUrl(), { body: { format: 7 } });
    await vi.advanceTimersByTimeAsync(30_000);
    expect(r.api.isOn('new-checkout')).toBe(true);
    expect(r.api.stats().payloadErrors).toBe(1);
  });

  it('dispose() stops the timers', async () => {
    const r = open();
    await r.api.ready();
    r.mod.dispose();
    await vi.advanceTimersByTimeAsync(120_000);
    expect(r.ff.urls()).toEqual([versionUrl('17')]);
  });
});

describe('QA forcing (D10, M2)', () => {
  const p = payload();
  const idA = idIn(p, 'A');
  const idB = idIn(p, 'B');

  const forcedRig = (config: FlagsConfig = {}) =>
    make(
      { payload: p, poll_interval_ms: 0, ...config },
      { host: fakeHost({ ids: { anonymousId: idA, groups: {} } }) },
    );

  it('?hx_force forces the variant, logs nothing and writes the _hx_force cookie', () => {
    window.history.replaceState(null, '', '/?hx_force=AB-1:B');
    const r = forcedRig();
    expect(r.api.getVariant('AB-1')).toBe('B');
    expect(r.api.isOn('new-checkout')).toBe(true);
    r.api.track('AB-1');
    expect(r.host.exposures()).toEqual([]);
    expect(document.cookie).toContain('_hx_force=AB-1%3AB');
  });

  it('the cookie forces on later page views', () => {
    document.cookie = '_hx_force=' + encodeURIComponent('AB-1:B') + '; Path=/';
    const r = forcedRig();
    expect(r.api.getVariant('AB-1')).toBe('B');
    r.api.track('AB-1');
    expect(r.host.exposures()).toEqual([]);
  });

  it('an empty ?hx_force clears the cookie and forces nothing', () => {
    document.cookie = '_hx_force=' + encodeURIComponent('AB-1:B') + '; Path=/';
    window.history.replaceState(null, '', '/?hx_force=');
    const r = forcedRig();
    expect(document.cookie).not.toContain('_hx_force');
    expect(r.api.getVariant('AB-1')).toBe('A');
    expect(r.host.exposures()).toHaveLength(1);
  });

  it('the union of bootstrap forced, the cookie and the URL applies; the URL wins', () => {
    const pp = payload({
      features: {
        f1: { defaultValue: false, rules: [rule({ key: 'AB-1' })] },
        f2: { defaultValue: false, rules: [rule({ key: 'AB-2', seed: 'fedcba9876543210' })] },
        f3: { defaultValue: false, rules: [rule({ key: 'AB-3', seed: '1111111111111111' })] },
      },
      experiments: {
        'AB-1': { id: EXP_ID, unit_type: 'visitor', phase: 1 },
        'AB-2': { id: EXP_ID, unit_type: 'visitor', phase: 1 },
        'AB-3': { id: EXP_ID, unit_type: 'visitor', phase: 1 },
      },
    });
    document.cookie = '_hx_force=' + encodeURIComponent('AB-2:B') + '; Path=/';
    window.history.replaceState(null, '', '/?hx_force=' + encodeURIComponent('AB-3:B,AB-1:A'));
    const r = make(
      { payload: pp, poll_interval_ms: 0, forced: { 'AB-1': 'B' } },
      { host: fakeHost({ ids: { anonymousId: idB, groups: {} } }) },
    );
    expect(r.api.getVariant('AB-1')).toBe('A'); // the URL beats the bootstrap
    expect(r.api.getVariant('AB-3')).toBe('B');
    expect(r.host.exposures()).toEqual([]);
    // the URL replaced the cookie (as the server helper does), so AB-2 is not forced any more
    r.api.getVariant('AB-2');
    expect(r.host.exposures().map((e) => e.experiment_key)).toEqual(['AB-2']);
  });

  it('unknown experiments and malformed values are ignored', () => {
    window.history.replaceState(null, '', '/?hx_force=garbage,AB-9:B,AB-1:Z');
    const r = forcedRig();
    r.api.getVariant('AB-1');
    expect(r.host.exposures()).toHaveLength(1);
  });
});

describe('sticky bucketing (D8)', () => {
  const stickyRule = rule({ disableStickyBucketing: false });
  const p = payload({ rules: [stickyRule] });
  const id = idIn(p, 'A');
  const cookieName = (): string =>
    document.cookie.split('; ').find((c) => c.startsWith('_hx_sb_')) ?? '';

  it('writes assignments to _hx_sb_ cookies while device use is allowed and honours stored ones', () => {
    const host = fakeHost({ ids: { anonymousId: id, groups: {} } });
    const r = make({ payload: p, poll_interval_ms: 0 }, { host });
    expect(r.api.getVariant('AB-1')).toBe('A');
    expect(cookieName()).toMatch(/^_hx_sb_visitor_id/);
    const doc = JSON.parse(decodeURIComponent(cookieName().split('=')[1] ?? '')) as {
      attributeName: string;
      attributeValue: string;
      assignments: Record<string, string>;
    };
    expect(doc.attributeName).toBe('visitor_id');
    expect(doc.attributeValue).toBe(id);
    expect(Object.values(doc.assignments)).toEqual(['A']);
    // a changed experiment no longer moves this visitor: seed change would normally flip some ids
    const keyName = Object.keys(doc.assignments)[0] as string;
    const forced = { ...doc, assignments: { [keyName]: 'B' } };
    const name = cookieName().split('=')[0] as string;
    document.cookie = `${name}=${encodeURIComponent(JSON.stringify(forced))}; Path=/`;
    const r2 = make(
      { payload: p, poll_interval_ms: 0 },
      { host: fakeHost({ ids: { anonymousId: id, groups: {} } }) },
    );
    expect(r2.api.getVariant('AB-1')).toBe('B');
  });

  it('is off without device use, and withdrawal deletes every _hx_sb_ cookie', () => {
    const host = fakeHost({ ids: { anonymousId: id, groups: {} } });
    const r = make({ payload: p, poll_interval_ms: 0 }, { host });
    r.api.getVariant('AB-1');
    document.cookie = '_hx_sb_other=1; Path=/';
    expect(document.cookie).toContain('_hx_sb_');
    host.change({ mayUseDevice: false, ids: { groups: {} } });
    expect(document.cookie).not.toContain('_hx_sb_');
    const noDevice = fakeHost({ mayUseDevice: false, ids: { anonymousId: id, groups: {} } });
    const r2 = make({ payload: p, poll_interval_ms: 0 }, { host: noDevice });
    r2.api.getVariant('AB-1');
    expect(document.cookie).not.toContain('_hx_sb_');
  });

  it('an experiment that does not opt in is not sticky', () => {
    const p2 = payload({ rules: [rule({ disableStickyBucketing: true })] });
    const r = make(
      { payload: p2, poll_interval_ms: 0 },
      { host: fakeHost({ ids: { anonymousId: id, groups: {} } }) },
    );
    r.api.getVariant('AB-1');
    expect(document.cookie).not.toContain('_hx_sb_');
  });
});

describe('template call before the module loads (hxfq)', () => {
  const p = payload();
  const id = idIn(p, 'B');

  it('drains a queue pushed before setup, and keeps accepting pushes afterwards', () => {
    const w = window as unknown as { hxfq?: unknown };
    w.hxfq = [['track', 'AB-1']];
    const host = fakeHost({ ids: { anonymousId: id, groups: {} } });
    const r = make({ payload: p, poll_interval_ms: 0 }, { host });
    expect(host.exposures()).toHaveLength(1);
    (w.hxfq as { push(c: unknown[]): number }).push(['track', 'AB-1']);
    expect(host.exposures()).toHaveLength(1); // deduped
    expect(r.api.stats().deduped).toBe(1);
  });

  it('ignores malformed queue entries', () => {
    const w = window as unknown as { hxfq?: unknown };
    w.hxfq = [['nope'], 'x', ['track'], ['track', 5]];
    const r = make(
      { payload: p, poll_interval_ms: 0 },
      { host: fakeHost({ ids: { anonymousId: id, groups: {} } }) },
    );
    expect(r.host.exposures()).toEqual([]);
  });
});

describe('before setup', () => {
  it('the api returns the fallback until the module is set up', () => {
    const mod = createFlagsModule({ payload: payload() });
    modules.push(mod);
    expect(mod.api.isOn('new-checkout')).toBe(false);
    expect(mod.api.getValue('new-checkout', 3)).toBe(3);
    expect(mod.api.getVariant('AB-1')).toBeUndefined();
    expect(() => {
      mod.api.track('AB-1');
    }).not.toThrow();
  });
});

describe('exposures go through the tracker with exact properties', () => {
  it('experiment_exposure with the ADR-0061 property set', async () => {
    const p = payload();
    const id = idIn(p, 'B');
    const host = fakeHost({ ids: { anonymousId: id, groups: {} } });
    const { api } = make({ payload: p, poll_interval_ms: 0 }, { host });
    api.isOn('new-checkout');
    expect(host.tracked).toHaveLength(1);
    expect(host.tracked[0]?.event).toBe('experiment_exposure');
    expect(Object.keys(host.tracked[0]?.props ?? {}).sort()).toEqual(
      [
        'experiment_id',
        'experiment_key',
        'flag_key',
        'hash_version',
        'phase',
        'sdk',
        'sdk_version',
        'source',
        'unit_id',
        'unit_type',
        'variation_index',
        'variation_key',
      ].sort(),
    );
    await settle();
  });
});

describe('a server render that did not enrol the visitor', () => {
  const p = payload({ version: '17' });
  const idB = idIn(p, 'B');
  const unenrolled = {
    ...base,
    payload_version: '17',
    assigned: {},
    enrolled: false,
    source: 'server' as const,
    poll_interval_ms: 0,
  };

  function held(): { hold: Promise<void>; release: () => void } {
    let release: () => void = () => undefined;
    const hold = new Promise<void>((r) => {
      release = r;
    });
    return { hold, release };
  }

  it('a queued track() logs nothing when consent is granted while the payload loads', async () => {
    const w = window as unknown as { hxfq?: unknown };
    w.hxfq = [['track', 'AB-1']];
    const host = fakeHost({ mayUseDevice: false, ids: { groups: {} } });
    const { hold, release } = held();
    const { api } = make(unenrolled, { host, routes: { [versionUrl('17')]: { body: p, hold } } });
    host.change({ mayUseDevice: true, ids: { anonymousId: idB, groups: {} } });
    release();
    await api.ready();
    await vi.advanceTimersByTimeAsync(400);
    api.track('AB-1');
    expect(host.exposures()).toEqual([]);
  });

  it('an edge render is treated the same way', async () => {
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    const { api } = make(
      { ...unenrolled, source: 'edge' },
      { host, routes: { [versionUrl('17')]: { body: p } } },
    );
    api.track('AB-1');
    await api.ready();
    api.track('AB-1');
    expect(host.exposures()).toEqual([]);
  });

  it('client-side evaluations keep their behaviour: getVariant from page code still logs', async () => {
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    const { api } = make(unenrolled, { host, routes: { [versionUrl('17')]: { body: p } } });
    await api.ready();
    expect(api.getVariant('AB-1')).toBe('B');
    expect(host.exposures()).toHaveLength(1);
    expect(host.exposures()[0]).toMatchObject({ experiment_key: 'AB-1', variation_key: 'B' });
  });

  it('an experiment the server did enrol is still tracked', async () => {
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    const { api } = make(
      { ...unenrolled, assigned: { 'AB-1': 'B' } },
      { host, routes: { [versionUrl('17')]: { body: p } } },
    );
    await api.ready();
    api.track('AB-1');
    expect(host.exposures()).toHaveLength(1);
  });

  it('a bootstrap without the enrolled field (an older server) behaves as before', async () => {
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    const older: FlagsConfig = { ...unenrolled };
    delete older.enrolled;
    const { api } = make(older, { host, routes: { [versionUrl('17')]: { body: p } } });
    await api.ready();
    api.track('AB-1');
    expect(host.exposures()).toHaveLength(1);
  });

  it('a browser-source bootstrap with enrolled:false does not suppress', async () => {
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    const { api } = make(
      { ...unenrolled, source: 'browser' },
      { host, routes: { [versionUrl('17')]: { body: p } } },
    );
    await api.ready();
    api.track('AB-1');
    expect(host.exposures()).toHaveLength(1);
  });
});

describe('a stalled refresh fetch recovers', () => {
  const v17 = payload({ version: '17' });
  const idB = idIn(v17, 'B');
  const never = new Promise<void>(() => undefined);

  function open() {
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    return make(
      { ...base, payload_version: '17', assigned: { 'AB-1': 'B' }, source: 'server' },
      { host, routes: { [versionUrl('17')]: { body: v17 }, [latestUrl()]: { body: v17 } } },
    );
  }

  for (const [name, stalled] of [
    ['headers never arrive', { body: v17, hold: never }],
    ['headers arrive and the body stalls', { body: v17, holdBody: never }],
  ] as const) {
    it(`${name}: after the deadline the next poll runs and a kill switch is applied; the last good payload serves meanwhile`, async () => {
      const r = open();
      await r.api.ready();
      expect(r.api.isOn('new-checkout')).toBe(true);
      r.ff.set(latestUrl(), stalled);
      await vi.advanceTimersByTimeAsync(30_000); // the poll starts and stalls
      expect(r.ff.urls()).toEqual([versionUrl('17'), latestUrl()]);
      await vi.advanceTimersByTimeAsync(5_000);
      expect(r.api.isOn('new-checkout')).toBe(true); // still the last good payload
      expect(r.api.stats().fetchErrors).toBe(0);
      r.ff.set(latestUrl(), { body: killed('18') });
      await vi.advanceTimersByTimeAsync(6_000); // past the 10 s deadline
      expect(r.api.stats().fetchErrors).toBe(1);
      expect(r.api.stats().payloadVersion).toBe('17');
      expect(r.api.isOn('new-checkout')).toBe(true);
      expect(r.api.getVariant('AB-1')).toBe('B');
      await vi.advanceTimersByTimeAsync(30_000); // the next poll was scheduled after the timeout
      expect(r.ff.urls()).toHaveLength(3);
      expect(r.api.isOn('new-checkout')).toBe(false);
      expect(r.api.stats().payloadVersion).toBe('18');
    });
  }
});
