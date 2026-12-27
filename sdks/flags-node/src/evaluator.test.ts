import { exposureDiff, loadFlagScenarios } from '@wrapt/analytics-conformance';
import { afterEach, describe, expect, it } from 'vitest';
import { CLIENT_KEY, payload, rig, rule, type Rig } from './test-helpers.ts';

const rigs: Rig[] = [];
afterEach(async () => {
  for (const r of rigs.splice(0)) await r.close();
});

const COUNTERS = [
  'exposures',
  'deduped',
  'missingHashAttribute',
  'invalidUnitId',
  'invalidRules',
  'payloadErrors',
  'handoffMismatch',
];

describe('scenario vectors (target node), end to end through the receiver', () => {
  const scenarios = loadFlagScenarios('node');
  it('has scenarios', () => {
    expect(scenarios.length).toBeGreaterThanOrEqual(10);
  });
  it.each(scenarios.map((s) => [s.name, s] as const))('%s', async (_name, s) => {
    const r = await rig({ publish: false });
    rigs.push(r);
    r.server.setPayload(CLIENT_KEY, s.payload as { payload_version: string });
    const flags = r.flags();
    await flags.ready();
    const identity = { ...s.identity };
    const ev = flags.evaluator({
      ...identity,
      ...(s.attributes ? { attributes: s.attributes } : {}),
      ...(s.force ? { forced: s.force } : {}),
      ...(s.tracking === false ? { tracking: false } : {}),
    });
    for (const c of s.calls) {
      const key = c.args[0] as string;
      let got: unknown;
      if (c.method === 'isOn') got = ev.isOn(key);
      else if (c.method === 'getValue') got = ev.getValue(key, c.args[1]);
      else if (c.method === 'getVariant') got = ev.getVariant(key) ?? null;
      else ev.track(key);
      if (c.expect !== undefined) expect(got, `${c.method}(${key})`).toEqual(c.expect);
    }
    await r.analytics.flush({ timeout: 2000 });
    const msgs = r.delivered();
    expect(msgs).toHaveLength(s.expect.exposures.length);
    s.expect.exposures.forEach((want, i) => {
      const m = msgs[i] as Record<string, unknown>;
      expect(m.type).toBe('track');
      expect(m.event).toBe('experiment_exposure');
      const id = identity;
      if (id.userId) expect(m.userId).toBe(id.userId);
      else expect(m.userId).toBeUndefined();
      if (id.anonymousId) expect(m.anonymousId).toBe(id.anonymousId);
      expect(
        exposureDiff(want, m.properties as Record<string, unknown>, 'server'),
        `exposure ${i}`,
      ).toBeUndefined();
    });
    if (s.expect.stats) {
      const stats = flags.stats() as unknown as Record<string, number>;
      for (const k of COUNTERS) {
        expect(stats[k], k).toBe(s.expect.stats[k] ?? 0);
      }
      expect(stats.exposureNoIdentity).toBe(0);
    }
  });
});

describe('product evaluator', () => {
  it('drops and counts an exposure without a user or anonymous id', async () => {
    const r = await rig({ publish: false });
    rigs.push(r);
    r.server.setPayload(
      CLIENT_KEY,
      payload({ rules: [rule({ hashAttribute: 'account_id' })], unitType: 'account' }),
    );
    const flags = r.flags();
    await flags.ready();
    const ev = flags.evaluator({ accountId: 'acct-1' });
    expect(ev.getVariant('AB-1')).toBeDefined(); // enrolled, returns the variant
    await r.analytics.flush({ timeout: 1000 });
    expect(r.delivered()).toHaveLength(0);
    expect(flags.stats()).toMatchObject({ exposureNoIdentity: 1, exposures: 1 });
  });

  it('passes the consent through to the analytics call', async () => {
    const r = await rig();
    rigs.push(r);
    const flags = r.flags();
    await flags.ready();
    flags
      .evaluator({
        anonymousId: '018f2b6c-0000-7000-8000-000000000004',
        consent: { analytics: 'granted' },
      })
      .track('AB-1');
    await r.analytics.flush({ timeout: 2000 });
    const m = r.delivered()[0] as { context: { consent?: { analytics?: string } } };
    expect(m.context.consent?.analytics).toBe('granted');
  });

  it('uses the sdk name and version in the exposure', async () => {
    const r = await rig();
    rigs.push(r);
    const flags = r.flags();
    await flags.ready();
    flags
      .evaluator({ userId: 'u1', anonymousId: '018f2b6c-0000-7000-8000-000000000004' })
      .track('AB-1');
    await r.analytics.flush({ timeout: 2000 });
    const m = r.delivered()[0] as { properties: Record<string, unknown>; userId: string };
    expect(m.properties).toMatchObject({
      sdk: 'flags-node',
      sdk_version: '0.0.0',
      source: 'server',
    });
    expect(m.userId).toBe('u1');
  });

  it('reads the account from the analytics group memory when accountId is not given (M4)', async () => {
    const r = await rig({ publish: false });
    rigs.push(r);
    r.server.setPayload(
      CLIENT_KEY,
      payload({ rules: [rule({ hashAttribute: 'account_id' })], unitType: 'account' }),
    );
    const flags = r.flags();
    await flags.ready();
    r.analytics.group({ userId: 'u1', groupId: 'acct-1', type: 'account' });
    expect(flags.evaluator({ userId: 'u9' }).getVariant('AB-1')).toBeUndefined();
    const ev = flags.evaluator({ userId: 'u1' });
    expect(ev.getVariant('AB-1')).toBe('B');
    await r.analytics.flush({ timeout: 2000 });
    const exposures = r.delivered().filter((m) => m.event === 'experiment_exposure');
    expect(exposures).toHaveLength(1);
    expect(exposures[0]).toMatchObject({
      userId: 'u1',
      properties: { unit_type: 'account', unit_id: 'acct-1', variation_key: 'B' },
    });
    // an explicit accountId wins
    expect(flags.evaluator({ userId: 'u1', accountId: 'acct-2' }).getVariant('AB-1')).toBeDefined();
  });
});
