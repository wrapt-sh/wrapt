import { describe, expect, it } from 'vitest';
import { EXP_ID, wrapt, payload, rule, visitorIn } from './test-helpers.ts';
import { FlagsEngine, formatForce, parseForce, UNIT_ATTRIBUTES } from './engine.ts';

const tracked = { tracking: true, source: 'browser' as const };

describe('constants and force grammar', () => {
  it('maps units to reserved attributes', () => {
    expect(UNIT_ATTRIBUTES).toEqual({
      visitor: 'visitor_id',
      user: 'user_id',
      account: 'account_id',
    });
  });
  it('parses and formats hx_force', () => {
    expect(parseForce('AB-14:B,AB-15:A')).toEqual({ 'AB-14': 'B', 'AB-15': 'A' });
    expect(parseForce('AB-14:B,garbage,:x,AB-2:,,AB-3:C')).toEqual({ 'AB-14': 'B', 'AB-3': 'C' });
    expect(parseForce(null)).toEqual({});
    expect(parseForce('')).toEqual({});
    expect(formatForce({ 'AB-14': 'B', 'AB-15': 'A' })).toBe('AB-14:B,AB-15:A');
    expect(formatForce({})).toBe('');
  });
});

describe('setPayload (D3)', () => {
  it('accepts format 1', () => {
    const { engine } = wrapt();
    expect(engine.hasPayload()).toBe(false);
    expect(engine.setPayload(payload())).toEqual({ ok: true });
    expect(engine.hasPayload()).toBe(true);
    expect(engine.payloadVersion()).toBe('17');
  });
  it('rejects unknown format, non-objects, bad features; keeps the last good payload', () => {
    const { engine } = wrapt(payload());
    for (const bad of [{ ...payload(), format: 2 }, null, 'x', [], { format: 1 }]) {
      const r = engine.setPayload(bad);
      expect(r.ok).toBe(false);
    }
    expect(engine.payloadVersion()).toBe('17');
    expect(engine.stats().payloadErrors).toBe(5);
  });
  it('drops invalid experiment rules and keeps the flag with its other rules', () => {
    const good = rule({ key: 'AB-1' });
    const cases: Record<string, unknown>[] = [
      rule({ key: 'AB-9' }), // no experiments entry
      rule({ key: 'AB-1', meta: [{ key: 'A' }] }), // meta short
      rule({ key: 'AB-1', meta: undefined }),
      rule({ key: 'AB-1', hashVersion: 1 }),
      rule({ key: 'AB-1', hashAttribute: 'user_id' }), // unit mismatch
    ];
    for (const bad of cases) {
      const { engine } = wrapt(
        payload({ rules: [{ force: true, id: 'kill' }, bad, { force: 'x', condition: { n: 1 } }] }),
      );
      expect(engine.stats().invalidRules).toBe(1);
      expect(engine.payload()?.features['new-checkout']?.rules).toHaveLength(2);
    }
    const ok = wrapt(payload({ rules: [good] }));
    expect(ok.engine.stats().invalidRules).toBe(0);
  });
});

describe('units and attributes (D4)', () => {
  it('enrols a visitor and fires one exposure with the ADR-0061 properties', () => {
    const h = wrapt(payload());
    const id = visitorIn(h.engine, 'B');
    const s = h.engine.scope({ ids: { visitorId: id }, ...tracked });
    expect(s.getVariant('AB-1')).toBe('B');
    expect(h.exposures).toHaveLength(1);
    expect(h.exposures[0]?.exposure).toEqual({
      experiment_key: 'AB-1',
      experiment_id: EXP_ID,
      phase: 2,
      variation_key: 'B',
      variation_index: 1,
      unit_type: 'visitor',
      unit_id: id,
      flag_key: 'new-checkout',
      hash_version: 2,
      sdk: 'flags-core-test',
      sdk_version: '0.0.0',
      source: 'browser',
    });
    expect(h.engine.stats().exposures).toBe(1);
  });

  it('isOn, getValue and track fire the same exposure paths', () => {
    for (const call of ['isOn', 'getValue', 'track'] as const) {
      const h = wrapt(payload());
      const id = visitorIn(h.engine, 'B');
      const s = h.engine.scope({ ids: { visitorId: id }, ...tracked });
      if (call === 'isOn') expect(s.isOn('new-checkout')).toBe(true);
      if (call === 'getValue') expect(s.getValue('new-checkout', false)).toBe(true);
      if (call === 'track') s.track('AB-1');
      expect(h.exposures).toHaveLength(1);
    }
  });

  it('does not fire when tracking is off, but assigned() still reports', () => {
    const h = wrapt(payload());
    const id = visitorIn(h.engine, 'A');
    const s = h.engine.scope({ ids: { visitorId: id }, tracking: false, source: 'server' });
    expect(s.getVariant('AB-1')).toBe('A');
    expect(h.exposures).toHaveLength(0);
    expect(s.assigned()).toEqual({ 'AB-1': 'A' });
  });

  it('caller attributes win over ids', () => {
    const h = wrapt(payload());
    const a = visitorIn(h.engine, 'A');
    const b = visitorIn(h.engine, 'B');
    const s = h.engine.scope({ ids: { visitorId: a }, attributes: { visitor_id: b }, ...tracked });
    expect(s.getVariant('AB-1')).toBe('B');
  });

  it('treats a missing hash attribute as not enrolled and counts it', () => {
    const h = wrapt(payload());
    const s = h.engine.scope({ ids: {}, ...tracked });
    expect(s.getVariant('AB-1')).toBeUndefined();
    expect(s.isOn('new-checkout')).toBe(false);
    expect(h.exposures).toHaveLength(0);
    expect(h.engine.stats().missingHashAttribute).toBe(2);
  });

  it('removes non-ASCII and empty unit ids; counts non-ASCII', () => {
    const h = wrapt(
      payload({
        rules: [rule({ hashAttribute: 'user_id' })],
        experiments: { 'AB-1': { id: EXP_ID, unit_type: 'user', phase: 1 } },
      }),
    );
    const s = h.engine.scope({ ids: { userId: 'usér-1' }, ...tracked });
    expect(s.getVariant('AB-1')).toBeUndefined();
    expect(h.engine.stats().invalidUnitId).toBe(1);
    h.engine.scope({ ids: { userId: '' }, ...tracked }).getVariant('AB-1');
    h.engine.scope({ ids: { userId: 'bad\u007f' }, ...tracked }).getVariant('AB-1');
    expect(h.engine.stats().invalidUnitId).toBe(2);
    expect(h.exposures).toHaveLength(0);
  });

  it('supports user and account units', () => {
    for (const [unit, attr, key] of [
      ['user', 'user_id', 'userId'],
      ['account', 'account_id', 'accountId'],
    ] as const) {
      const h = wrapt(
        payload({
          rules: [rule({ hashAttribute: attr })],
          experiments: { 'AB-1': { id: EXP_ID, unit_type: unit, phase: 1 } },
        }),
      );
      for (let i = 0; i < 50 && h.exposures.length === 0; i++) {
        h.engine.scope({ ids: { [key]: `id-${i}` }, ...tracked }).track('AB-1');
      }
      expect(h.exposures[0]?.exposure.unit_type).toBe(unit);
      expect(h.exposures[0]?.exposure.unit_id).toMatch(/^id-/);
    }
  });

  it('honours condition, coverage and namespace', () => {
    const miss = (r: Record<string, unknown>) => {
      const h = wrapt(payload({ rules: [r] }));
      const s = h.engine.scope({
        ids: { visitorId: 'v-1' },
        attributes: { country: 'FR' },
        ...tracked,
      });
      expect(s.getVariant('AB-1')).toBeUndefined();
      expect(h.exposures).toHaveLength(0);
    };
    miss(rule({ condition: { country: 'DE' } }));
    miss(rule({ coverage: 0 }));
    miss(rule({ namespace: ['layer', 0, 0] }));
  });
});

describe('unknown flags and payloads', () => {
  it('returns fallbacks without a payload or for unknown flags', () => {
    const h = wrapt();
    const s = h.engine.scope({ ids: { visitorId: 'v' }, ...tracked });
    expect(s.isOn('x')).toBe(false);
    expect(s.getValue('x', 7)).toBe(7);
    expect(s.getVariant('AB-1')).toBeUndefined();
    s.track('AB-1');
    const h2 = wrapt(payload());
    expect(h2.engine.scope({ ids: {}, ...tracked }).getValue('nope', 'fb')).toBe('fb');
  });
  it('getValue falls back when the value is null', () => {
    const h = wrapt(payload({ features: { f: { defaultValue: null } }, experiments: {} }));
    expect(h.engine.scope({ ids: {}, ...tracked }).getValue('f', 3)).toBe(3);
  });
});

describe('de-duplication (D7)', () => {
  it('fires once per (experiment, phase, unit, variation) and counts duplicates', () => {
    const h = wrapt(payload());
    const id = visitorIn(h.engine, 'A');
    for (let i = 0; i < 3; i++) {
      h.engine.scope({ ids: { visitorId: id }, ...tracked }).isOn('new-checkout');
    }
    expect(h.exposures).toHaveLength(1);
    expect(h.engine.stats()).toMatchObject({ exposures: 1, deduped: 2 });
  });
  it('fires again after the TTL', () => {
    const h = wrapt(payload(), { dedupe: { ttlMs: 1000 } });
    const id = visitorIn(h.engine, 'A');
    const go = () => {
      h.engine.scope({ ids: { visitorId: id }, ...tracked }).track('AB-1');
    };
    go();
    h.clock.now += 999;
    go();
    expect(h.exposures).toHaveLength(1);
    h.clock.now += 2;
    go();
    expect(h.exposures).toHaveLength(2);
  });
  it('is bounded: the oldest key is evicted', () => {
    const h = wrapt(payload(), { dedupe: { max: 2 } });
    const run = (n: number) => {
      h.engine.scope({ ids: { visitorId: `v-${n}` }, ...tracked }).track('AB-1');
    };
    run(1);
    run(2);
    run(3);
    run(1);
    // v-1 was evicted by v-3, so it fires twice; v-2 and v-3 once.
    const fired = h.exposures.map((e) => e.exposure.unit_id);
    expect(fired.filter((x) => x === 'v-1')).toHaveLength(2);
  });
});

describe('forcing (D10)', () => {
  it('forces a variant by key and never fires', () => {
    const h = wrapt(payload());
    const id = visitorIn(h.engine, 'A');
    const s = h.engine.scope({ ids: { visitorId: id }, forced: { 'AB-1': 'B' }, ...tracked });
    expect(s.getVariant('AB-1')).toBe('B');
    expect(s.isOn('new-checkout')).toBe(true);
    s.track('AB-1');
    expect(h.exposures).toHaveLength(0);
    expect(h.engine.stats().handoffMismatch).toBe(0);
  });
  it('ignores unknown experiments and variations', () => {
    const h = wrapt(payload());
    const id = visitorIn(h.engine, 'A');
    const s = h.engine.scope({
      ids: { visitorId: id },
      forced: { 'AB-9': 'B', 'AB-1': 'Z' },
      ...tracked,
    });
    expect(s.getVariant('AB-1')).toBe('A');
  });
  it('a kill-switch force rule before the experiment wins and logs nothing', () => {
    const h = wrapt(payload({ rules: [{ id: 'kill', force: false }, rule()] }));
    const s = h.engine.scope({
      ids: { visitorId: visitorIn(wrapt(payload()).engine, 'B') },
      ...tracked,
    });
    expect(s.isOn('new-checkout')).toBe(false);
    expect(s.getVariant('AB-1')).toBeUndefined();
    expect(h.exposures).toHaveLength(0);
  });
});

describe('hand-off hint (D8)', () => {
  it('uses the hint source when the variant agrees', () => {
    const h = wrapt(payload());
    const id = visitorIn(h.engine, 'B');
    h.engine
      .scope({
        ids: { visitorId: id },
        hint: { assigned: { 'AB-1': 'B' }, source: 'server' },
        ...tracked,
      })
      .track('AB-1');
    expect(h.exposures[0]?.exposure.source).toBe('server');
    expect(h.exposures[0]?.exposure.handoff_mismatch).toBeUndefined();
  });
  it('experiments not in the hint use the scope source', () => {
    const h = wrapt(payload());
    const id = visitorIn(h.engine, 'B');
    h.engine
      .scope({ ids: { visitorId: id }, hint: { assigned: {}, source: 'server' }, ...tracked })
      .track('AB-1');
    expect(h.exposures[0]?.exposure.source).toBe('browser');
  });
  it('logs the hinted variant with handoff_mismatch once per scope', () => {
    const h = wrapt(payload());
    const id = visitorIn(h.engine, 'B');
    const s = h.engine.scope({
      ids: { visitorId: id },
      hint: { assigned: { 'AB-1': 'A' }, source: 'server' },
      ...tracked,
    });
    s.track('AB-1');
    s.isOn('new-checkout');
    expect(h.exposures).toHaveLength(1);
    expect(h.exposures[0]?.exposure).toMatchObject({
      variation_key: 'A',
      variation_index: 0,
      source: 'server',
      handoff_mismatch: true,
    });
    expect(h.engine.stats().handoffMismatch).toBe(1);
  });
  it('forced experiments never log, even with a hint', () => {
    const h = wrapt(payload());
    const id = visitorIn(h.engine, 'A');
    h.engine
      .scope({
        ids: { visitorId: id },
        forced: { 'AB-1': 'B' },
        hint: { assigned: { 'AB-1': 'A' }, source: 'server' },
        ...tracked,
      })
      .track('AB-1');
    expect(h.exposures).toHaveLength(0);
    expect(h.engine.stats().handoffMismatch).toBe(0);
  });
});

describe('sticky bucketing', () => {
  it('passes the service only when the scope asks for it', () => {
    const store: Record<string, unknown> = {};
    const service = {
      getAllAssignmentsSync: () => store,
      saveAssignments: (doc: { attributeName: string; attributeValue: string }) => {
        store[`${doc.attributeName}||${doc.attributeValue}`] = doc;
        return Promise.resolve();
      },
    };
    const r = rule({ disableStickyBucketing: false });
    const h = wrapt(payload({ rules: [r] }), { stickyBucketService: service });
    const id = visitorIn(h.engine, 'A');
    h.engine.scope({ ids: { visitorId: id }, ...tracked }).track('AB-1');
    expect(Object.keys(store)).toHaveLength(0);
    h.engine.scope({ ids: { visitorId: id }, sticky: true, ...tracked }).track('AB-1');
    expect(Object.keys(store)).toEqual([`visitor_id||${id}`]);
  });
});

describe('engine type', () => {
  it('is constructible', () => {
    expect(
      new FlagsEngine({ sdk: 's', sdkVersion: '1', onExposure: () => undefined }),
    ).toBeTruthy();
  });
});
