import { exposureDiff, loadFlagScenarios } from '@wrapt/analytics-conformance';
import { JSDOM } from 'jsdom';
import { describe, expect, it } from 'vitest';
import { createFlagsModule } from './module.ts';
import { fakeFetch, fakeHost } from './testing.ts';

// Runs in the node project: `@wrapt/analytics-conformance` resolves its vector directory with
// `new URL('.', import.meta.url)`, which jsdom's global URL breaks. The module gets a jsdom window
// through its environment instead.

describe('scenario vectors through the module (source browser)', () => {
  const scenarios = loadFlagScenarios('web');
  it('has scenarios', () => {
    expect(scenarios.length).toBeGreaterThanOrEqual(15);
  });
  it.each(scenarios.map((s) => [s.name, s] as const))('%s', async (_name, s) => {
    const host = fakeHost({
      ids: {
        ...(s.identity?.anonymousId ? { anonymousId: s.identity.anonymousId } : {}),
        ...(s.identity?.userId ? { userId: s.identity.userId } : {}),
        groups: s.identity?.accountId ? { account: s.identity.accountId } : {},
      },
    });
    const dom = new JSDOM('<!doctype html><body></body>', { url: 'https://example.test/' });
    const ff = fakeFetch();
    const mod = createFlagsModule(
      {
        payload: s.payload,
        ...(s.attributes ? { attributes: s.attributes } : {}),
        ...(s.force ? { forced: s.force } : {}),
        ...(s.hint ? { assigned: s.hint.assigned, source: s.hint.source } : {}),
        poll_interval_ms: 0,
      },
      { win: dom.window, fetch: ff.fetch },
    );
    mod.setup(host.host);
    const api = mod.api;
    await api.ready();
    for (const c of s.calls) {
      const key = c.args[0] as string;
      let got: unknown;
      if (c.method === 'isOn') got = api.isOn(key);
      else if (c.method === 'getValue') got = api.getValue(key, c.args[1]);
      else if (c.method === 'getVariant') got = api.getVariant(key) ?? null;
      else api.track(key);
      if (c.expect !== undefined) expect(got, `${c.method}(${key})`).toEqual(c.expect);
    }
    const exposures = host.exposures();
    expect(exposures).toHaveLength(s.expect.exposures.length);
    s.expect.exposures.forEach((want, i) => {
      expect(
        exposureDiff(want, exposures[i] as Record<string, unknown>, 'browser'),
        `exposure ${i}`,
      ).toBeUndefined();
    });
    if (s.expect.stats) {
      expect(api.stats()).toMatchObject({
        exposures: 0,
        deduped: 0,
        missingHashAttribute: 0,
        invalidUnitId: 0,
        invalidRules: 0,
        payloadErrors: 0,
        handoffMismatch: 0,
        ...s.expect.stats,
      });
    }
    for (const t of host.tracked) expect(t.event).toBe('experiment_exposure');
    mod.dispose();
    dom.window.close();
  });
});
