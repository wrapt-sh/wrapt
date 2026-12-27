import { exposureDiff, loadFlagScenarios } from '@wrapt/analytics-conformance';
import { describe, expect, it } from 'vitest';
import { FlagsEngine, type Exposure, type FlagsStats } from './engine.ts';

describe('flags scenario vectors (target core)', () => {
  const scenarios = loadFlagScenarios('core');
  it('has scenarios', () => {
    expect(scenarios.length).toBeGreaterThanOrEqual(12);
  });
  it.each(scenarios.map((s) => [s.name, s] as const))('%s', (_name, s) => {
    const exposures: Exposure[] = [];
    const engine = new FlagsEngine({
      sdk: 'flags-core-test',
      sdkVersion: '0.0.0',
      onExposure: (e) => exposures.push(e),
    });
    expect(engine.setPayload(s.payload)).toEqual({ ok: true });
    const source = s.source ?? 'server';
    const scope = engine.scope({
      ids: {
        ...(s.identity?.anonymousId ? { visitorId: s.identity.anonymousId } : {}),
        ...(s.identity?.userId ? { userId: s.identity.userId } : {}),
        ...(s.identity?.accountId ? { accountId: s.identity.accountId } : {}),
      },
      ...(s.attributes ? { attributes: s.attributes } : {}),
      ...(s.force ? { forced: s.force } : {}),
      ...(s.hint ? { hint: s.hint } : {}),
      tracking: s.tracking ?? true,
      source,
    });
    for (const c of s.calls) {
      const key = c.args[0] as string;
      let got: unknown;
      if (c.method === 'isOn') got = scope.isOn(key);
      else if (c.method === 'getValue') got = scope.getValue(key, c.args[1]);
      else if (c.method === 'getVariant') got = scope.getVariant(key) ?? null;
      else scope.track(key);
      if (c.expect !== undefined) expect(got, `${c.method}(${key})`).toEqual(c.expect);
    }
    expect(exposures).toHaveLength(s.expect.exposures.length);
    s.expect.exposures.forEach((want, i) => {
      expect(
        exposureDiff(want, exposures[i] as unknown as Record<string, unknown>, source),
        `exposure ${i}`,
      ).toBeUndefined();
    });
    if (s.expect.stats) {
      const stats = engine.stats();
      const expected: FlagsStats = {
        exposures: 0,
        deduped: 0,
        missingHashAttribute: 0,
        invalidUnitId: 0,
        invalidRules: 0,
        payloadErrors: 0,
        handoffMismatch: 0,
        ...s.expect.stats,
      };
      expect(stats).toEqual(expected);
    }
  });
});
