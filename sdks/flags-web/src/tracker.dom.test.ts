import type { Message } from '@wrapt/analytics-core';
import { createTracker, type Hx } from '@wrapt/analytics-web';
import { afterEach, describe, expect, it } from 'vitest';
import { createFlagsModule, type FlagsApi, type FlagsModule } from './module.ts';
import { EXP_ID, idIn, payload, rule } from './testing.ts';

// The module on the real tracker: ids, consent gate and the hx.flags api exposure.

const p = payload();
const idB = idIn(p, 'B');
let hx: Hx | undefined;
let mod: FlagsModule | undefined;

afterEach(() => {
  mod?.dispose();
  hx?.destroy();
  mod = undefined;
  hx = undefined;
  delete (window as unknown as { __hxp?: unknown }).__hxp;
  document.cookie = '_hx_id=; Max-Age=0; Path=/';
  document.cookie = '_hx_consent=; Max-Age=0; Path=/';
  document.documentElement.className = '';
  document.head.innerHTML = '';
  document.body.innerHTML = '';
});

function rig(policy: 'full' | 'consent_required', cookie?: string) {
  (window as unknown as { __hxp?: unknown }).__hxp = { mode: policy, version: 1 };
  if (cookie) document.cookie = `_hx_id=${cookie}; Path=/`;
  const batches: Message[] = [];
  const fakeFetch = (_url: string, init?: RequestInit): Promise<Response> => {
    const body = JSON.parse(init?.body as string) as { batch: Message[] };
    batches.push(...body.batch);
    return Promise.resolve({ status: 202, headers: { get: () => null } } as unknown as Response);
  };
  const tracker = createTracker({
    fetch: fakeFetch as unknown as typeof fetch,
    sendBeacon: undefined,
    loadModules: false,
  });
  hx = tracker;
  mod = createFlagsModule({ payload: p, poll_interval_ms: 0 });
  return { tracker, batches };
}

const flagsOf = (t: Hx): FlagsApi => (t as unknown as { flags: FlagsApi }).flags;
const exposures = (m: Message[]): Message[] => m.filter((x) => x.event === 'experiment_exposure');

describe('hx.flags on the real tracker', () => {
  it('hx.use exposes hx.flags and an exposure travels as an experiment_exposure track event', async () => {
    const { tracker, batches } = rig('full', idB);
    tracker.init({ key: 'pk_test_example' });
    tracker.use(mod as FlagsModule);
    await flagsOf(tracker).ready();
    expect(flagsOf(tracker).getVariant('AB-1')).toBe('B');
    await tracker.flush();
    const sent = exposures(batches);
    expect(sent).toHaveLength(1);
    expect(sent[0]?.properties).toMatchObject({
      experiment_key: 'AB-1',
      variation_key: 'B',
      unit_id: idB,
      source: 'browser',
      sdk: 'flags-web',
    });
    expect(sent[0]?.anonymousId).toBe(idB);
  });

  it('consent required without a grant: no id, not enrolled, no exposure', async () => {
    const { tracker, batches } = rig('consent_required', idB);
    tracker.init({ key: 'pk_test_example' });
    tracker.use(mod as FlagsModule);
    await flagsOf(tracker).ready();
    expect(flagsOf(tracker).getVariant('AB-1')).toBeUndefined();
    flagsOf(tracker).track('AB-1');
    await tracker.flush();
    expect(exposures(batches)).toHaveLength(0);
  });

  it('consent granted later enrols the visitor from then on', async () => {
    const { tracker, batches } = rig('consent_required', idB);
    tracker.init({ key: 'pk_test_example' });
    tracker.use(mod as FlagsModule);
    await flagsOf(tracker).ready();
    expect(flagsOf(tracker).getVariant('AB-1')).toBeUndefined();
    tracker.consent({ analytics: true });
    expect(flagsOf(tracker).getVariant('AB-1')).toBe('B');
    await tracker.flush();
    expect(exposures(batches)).toHaveLength(1);
  });

  it('withdrawing consent drops the id: back to the control, nothing more logged', async () => {
    const { tracker, batches } = rig('full', idB);
    tracker.init({ key: 'pk_test_example' });
    tracker.use(mod as FlagsModule);
    await flagsOf(tracker).ready();
    expect(flagsOf(tracker).getVariant('AB-1')).toBe('B');
    tracker.consent({ analytics: false });
    expect(flagsOf(tracker).getVariant('AB-1')).toBeUndefined();
    await tracker.flush();
    expect(exposures(batches).length).toBeLessThanOrEqual(1);
  });

  it('the combined build order: the module is set up before init, the guard waits for init', async () => {
    document.body.innerHTML = `
      <div data-hx-exp="AB-1" data-hx-variant="A">control</div>
      <div data-hx-exp="AB-1" data-hx-variant="B">treatment</div>`;
    const { tracker, batches } = rig('full', idB);
    tracker.use(mod as FlagsModule); // sx.js: use() runs before the page's hx.init(...)
    await flagsOf(tracker).ready();
    expect(document.documentElement.className).toContain('hx-flags-guard');
    tracker.init({ key: 'pk_test_example' });
    expect(document.documentElement.className).not.toContain('hx-flags-guard');
    expect((document.body.children[1] as HTMLElement).hidden).toBe(false);
    expect((document.body.children[0] as HTMLElement).hidden).toBe(true);
    await tracker.flush();
    expect(exposures(batches)).toHaveLength(1);
  });

  it('A2-1: user and account experiments honour a consent withdrawal and still log the first exposure after a grant', async () => {
    const pp = payload({
      features: {
        'f-user': { defaultValue: false, rules: [rule({ key: 'AB-1', hashAttribute: 'user_id' })] },
        'f-account': {
          defaultValue: false,
          rules: [rule({ key: 'AB-2', hashAttribute: 'account_id', seed: 'fedcba9876543210' })],
        },
      },
      experiments: {
        'AB-1': { id: EXP_ID, unit_type: 'user', phase: 1 },
        'AB-2': { id: EXP_ID, unit_type: 'account', phase: 1 },
      },
    });
    (window as unknown as { __hxp?: unknown }).__hxp = { mode: 'full', version: 1 };
    const batches: Message[] = [];
    const fakeFetch = (_url: string, init?: RequestInit): Promise<Response> => {
      batches.push(...(JSON.parse(init?.body as string) as { batch: Message[] }).batch);
      return Promise.resolve({ status: 202, headers: { get: () => null } } as unknown as Response);
    };
    const tracker = createTracker({
      fetch: fakeFetch as unknown as typeof fetch,
      sendBeacon: undefined,
      loadModules: false,
    });
    hx = tracker;
    mod = createFlagsModule({ payload: pp, poll_interval_ms: 0 });
    tracker.init({ key: 'pk_test_example' });
    tracker.use(mod);
    await flagsOf(tracker).ready();
    tracker.identify('u-1');
    tracker.group('account', 'acme');
    tracker.consent({ analytics: false });

    // denied: not enrolled, nothing logged, and nothing consumed from the exposure deduplication
    expect(flagsOf(tracker).getVariant('AB-1')).toBeUndefined();
    expect(flagsOf(tracker).getVariant('AB-2')).toBeUndefined();
    await tracker.flush();
    expect(exposures(batches)).toHaveLength(0);

    tracker.consent({ analytics: true });
    expect(flagsOf(tracker).getVariant('AB-1')).toMatch(/^[AB]$/);
    expect(flagsOf(tracker).getVariant('AB-2')).toMatch(/^[AB]$/);
    flagsOf(tracker).getVariant('AB-1'); // a repeat stays deduplicated
    await tracker.flush();
    const sent = exposures(batches);
    expect(sent.map((m) => [m.properties?.experiment_key, m.properties?.unit_id]).sort()).toEqual([
      ['AB-1', 'u-1'],
      ['AB-2', 'acme'],
    ]);
  });
});
