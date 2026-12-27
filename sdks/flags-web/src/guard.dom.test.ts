import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFlagsModule, type FlagsConfig, type FlagsModule } from './module.ts';
import {
  CLIENT_KEY,
  FLAGS_HOST,
  fakeFetch,
  fakeHost,
  idIn,
  latestUrl,
  payload,
  rule,
  type FakeHost,
  type Route,
} from './testing.ts';

const modules: FlagsModule[] = [];
const p = payload();
const idA = idIn(p, 'A');
const idB = idIn(p, 'B');
const base = { client_key: CLIENT_KEY, flags_host: FLAGS_HOST };
const html = document.documentElement;

beforeEach(() => {
  vi.useFakeTimers();
  document.body.innerHTML = `
    <div id="ctl" data-hx-exp="AB-1" data-hx-variant="A">control</div>
    <div id="trt" data-hx-exp="AB-1" data-hx-variant="B">treatment</div>`;
});
afterEach(() => {
  for (const m of modules.splice(0)) m.dispose();
  vi.useRealTimers();
  html.className = '';
  document.head.innerHTML = '';
  document.body.innerHTML = '';
  Object.defineProperty(document, 'readyState', { configurable: true, value: 'complete' });
});

function make(config: FlagsConfig, host: FakeHost, routes: Record<string, Route> = {}) {
  const ff = fakeFetch(routes);
  const mod = createFlagsModule(config, { fetch: ff.fetch });
  modules.push(mod);
  mod.setup(host.host);
  return { mod, api: mod.api, host, ff };
}

const hidden = (id: string): boolean =>
  document.getElementById(id)?.hasAttribute('hidden') ?? false;
const guarded = (): boolean => html.className.includes('hx-flags-guard');
const styleText = (): string =>
  [...document.querySelectorAll('style')].map((s) => s.textContent).join('');

describe('anti-flicker guard (ADR-0071 7.4)', () => {
  it('hides [data-hx-exp] synchronously at setup, with a class on <html> and one style rule', () => {
    const hold = new Promise<void>(() => undefined);
    make({ ...base, poll_interval_ms: 0 }, fakeHost({ ids: { anonymousId: idB, groups: {} } }), {
      [latestUrl()]: { body: p, hold },
    });
    expect(guarded()).toBe(true);
    expect(styleText()).toMatch(/\[data-hx-exp\]/);
    expect(document.querySelectorAll('style')).toHaveLength(1);
  });

  it('shows the assigned variant, hides the others, removes the class and logs one exposure', async () => {
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    const { api } = make({ ...base, poll_interval_ms: 0 }, host, { [latestUrl()]: { body: p } });
    expect(guarded()).toBe(true);
    await api.ready();
    expect(guarded()).toBe(false);
    expect(hidden('trt')).toBe(false);
    expect(hidden('ctl')).toBe(true);
    expect(host.exposures()).toHaveLength(1);
    expect(host.exposures()[0]).toMatchObject({
      experiment_key: 'AB-1',
      variation_key: 'B',
      source: 'browser',
    });
  });

  it('shows the control for the control assignment (and logs it)', async () => {
    const host = fakeHost({ ids: { anonymousId: idA, groups: {} } });
    const { api } = make({ payload: p, poll_interval_ms: 0 }, host);
    await api.ready();
    expect(hidden('ctl')).toBe(false);
    expect(hidden('trt')).toBe(true);
    expect(host.exposures()[0]).toMatchObject({ variation_key: 'A' });
  });

  it('device use not allowed: control shown at once, zero exposures', async () => {
    const host = fakeHost({ mayUseDevice: false, ids: { groups: {} } });
    const { api } = make({ payload: p, poll_interval_ms: 0 }, host);
    await api.ready();
    expect(guarded()).toBe(false);
    expect(hidden('ctl')).toBe(false);
    expect(hidden('trt')).toBe(true);
    expect(host.exposures()).toEqual([]);
  });

  it('waits for the first-visit _hx_id within the window, then logs the exposure', async () => {
    const host = fakeHost({ ids: { groups: {} } });
    const { api } = make({ payload: p, poll_interval_ms: 0 }, host);
    await api.ready();
    expect(guarded()).toBe(true);
    await vi.advanceTimersByTimeAsync(100);
    expect(guarded()).toBe(true);
    host.quiet({ ids: { anonymousId: idB, groups: {} } }); // the tracker's first response set the cookie
    await vi.advanceTimersByTimeAsync(60);
    expect(guarded()).toBe(false);
    expect(hidden('trt')).toBe(false);
    expect(host.exposures()).toHaveLength(1);
  });

  it('waits for the tracker init (module set up before hx.init)', async () => {
    const host = fakeHost({ inited: false, mayUseDevice: false, ids: { groups: {} } });
    const { api } = make({ payload: p, poll_interval_ms: 0 }, host);
    await api.ready();
    expect(guarded()).toBe(true);
    host.change({ inited: true, mayUseDevice: true, ids: { anonymousId: idB, groups: {} } });
    expect(guarded()).toBe(false);
    expect(hidden('trt')).toBe(false);
    expect(host.exposures()).toHaveLength(1);
  });

  it('timeout at 300 ms: control shown, class removed, zero exposures, a late evaluation is ignored', async () => {
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    let release: () => void = () => undefined;
    const hold = new Promise<void>((r) => {
      release = r;
    });
    const { api } = make({ ...base, poll_interval_ms: 0 }, host, {
      [latestUrl()]: { body: p, hold },
    });
    await vi.advanceTimersByTimeAsync(299);
    expect(guarded()).toBe(true);
    await vi.advanceTimersByTimeAsync(2);
    expect(guarded()).toBe(false);
    expect(hidden('ctl')).toBe(false);
    expect(hidden('trt')).toBe(true);
    expect(api.stats().guardTimeouts).toBe(1);
    release();
    await api.ready();
    await vi.advanceTimersByTimeAsync(100);
    // the evaluation finishes late and says B, but the visitor saw the control
    expect(api.getVariant('AB-1')).toBe('B');
    api.track('AB-1');
    expect(host.exposures()).toEqual([]);
    expect(hidden('ctl')).toBe(false);
    expect(hidden('trt')).toBe(true);
  });

  it('after the timeout, experiments without guarded elements are still logged', async () => {
    const pp = payload({
      features: {
        f1: { defaultValue: false, rules: [rule({ key: 'AB-1' })] },
        f2: { defaultValue: false, rules: [rule({ key: 'AB-2', seed: 'fedcba9876543210' })] },
      },
      experiments: {
        'AB-1': { id: '018f2b6c-1111-7000-8000-000000000001', unit_type: 'visitor', phase: 1 },
        'AB-2': { id: '018f2b6c-1111-7000-8000-000000000002', unit_type: 'visitor', phase: 1 },
      },
    });
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    let release: () => void = () => undefined;
    const hold = new Promise<void>((r) => {
      release = r;
    });
    const { api } = make({ ...base, poll_interval_ms: 0 }, host, {
      [latestUrl()]: { body: pp, hold },
    });
    await vi.advanceTimersByTimeAsync(400);
    api.track('AB-2'); // the server template's call, queued: the payload is not in yet
    api.track('AB-1');
    release();
    await api.ready();
    expect(host.exposures().map((e) => e.experiment_key)).toEqual(['AB-2']);
    expect(api.stats().guardSuppressed).toBe(1);
  });

  it('guard_timeout_ms is honoured but capped at 300', async () => {
    const hold = new Promise<void>(() => undefined);
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    make({ ...base, poll_interval_ms: 0, guard_timeout_ms: 5000 }, host, {
      [latestUrl()]: { body: p, hold },
    });
    await vi.advanceTimersByTimeAsync(310);
    expect(guarded()).toBe(false);
    html.className = '';
    modules.splice(0).forEach((m) => {
      m.dispose();
    });
    make({ ...base, poll_interval_ms: 0, guard_timeout_ms: 100 }, host, {
      [latestUrl()]: { body: p, hold },
    });
    await vi.advanceTimersByTimeAsync(110);
    expect(guarded()).toBe(false);
  });

  it('an unassigned render shows the control at once', () => {
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    make({ ...base, payload_version: null }, host);
    expect(guarded()).toBe(false);
    expect(hidden('ctl')).toBe(false);
    expect(hidden('trt')).toBe(true);
    expect(host.exposures()).toEqual([]);
  });

  it('a forced experiment shows the forced variant and logs nothing', () => {
    const host = fakeHost({ ids: { anonymousId: idA, groups: {} } });
    make({ payload: p, poll_interval_ms: 0, forced: { 'AB-1': 'B' } }, host);
    expect(hidden('trt')).toBe(false);
    expect(hidden('ctl')).toBe(true);
    expect(host.exposures()).toEqual([]);
  });

  it('waits for the DOM to be parsed when the module runs in <head>', () => {
    Object.defineProperty(document, 'readyState', { configurable: true, value: 'loading' });
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    make({ payload: p, poll_interval_ms: 0 }, host);
    expect(guarded()).toBe(true);
    Object.defineProperty(document, 'readyState', { configurable: true, value: 'interactive' });
    document.dispatchEvent(new Event('DOMContentLoaded'));
    expect(guarded()).toBe(false);
    expect(hidden('trt')).toBe(false);
    expect(host.exposures()).toHaveLength(1);
  });

  it('elements that parse after the timeout also show only the control', async () => {
    Object.defineProperty(document, 'readyState', { configurable: true, value: 'loading' });
    const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
    make({ payload: p, poll_interval_ms: 0, guard_timeout_ms: 50 }, host);
    document.body.innerHTML = '';
    await vi.advanceTimersByTimeAsync(60);
    expect(guarded()).toBe(false);
    expect(styleText()).toMatch(/not\(\[data-hx-variant="A"\]\)/);
  });

  describe('the exposure matches what is displayed', () => {
    it('assignment B but only an A element: A is shown and nothing is logged', async () => {
      document.body.innerHTML =
        '<div id="ctl" data-hx-exp="AB-1" data-hx-variant="A">control</div>';
      const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
      const { api } = make({ payload: p, poll_interval_ms: 0 }, host);
      await api.ready();
      expect(guarded()).toBe(false);
      expect(hidden('ctl')).toBe(false);
      expect(host.exposures()).toEqual([]);
    });

    it('assignment B with a B element: B is shown and exactly one exposure for B is logged', async () => {
      const host = fakeHost({ ids: { anonymousId: idB, groups: {} } });
      const { api } = make({ payload: p, poll_interval_ms: 0 }, host);
      await api.ready();
      expect(hidden('trt')).toBe(false);
      expect(hidden('ctl')).toBe(true);
      expect(host.exposures()).toHaveLength(1);
      expect(host.exposures()[0]).toMatchObject({ experiment_key: 'AB-1', variation_key: 'B' });
    });

    it('assignment A (enrolled in the control) with an A element: A is shown and one exposure for A is logged', async () => {
      document.body.innerHTML =
        '<div id="ctl" data-hx-exp="AB-1" data-hx-variant="A">control</div>';
      const host = fakeHost({ ids: { anonymousId: idA, groups: {} } });
      const { api } = make({ payload: p, poll_interval_ms: 0 }, host);
      await api.ready();
      expect(hidden('ctl')).toBe(false);
      expect(host.exposures()).toHaveLength(1);
      expect(host.exposures()[0]).toMatchObject({ variation_key: 'A' });
    });
  });
});
