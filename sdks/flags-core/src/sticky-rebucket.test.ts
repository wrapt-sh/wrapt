import { loadFlagScenarios } from '@wrapt/analytics-conformance';
import { describe, expect, it } from 'vitest';
import { FlagsEngine, type Exposure } from './engine.ts';

// DT10 plan M2: a sticky assignment saved in phase 1 (keyed `AB-14__1`) must not follow the unit
// into phase 2, whose compiled rule has bucketVersion 2. The scenario format has no sticky field,
// so this test seeds the sticky store itself from the compiler-written vector.

type Rule = Record<string, unknown>;

function variantFor(payload: unknown, unit: string, assignments: Record<string, string>) {
  const store: Record<string, unknown> = {
    [`visitor_id||${unit}`]: {
      attributeName: 'visitor_id',
      attributeValue: unit,
      assignments,
    },
  };
  const service = {
    getAllAssignmentsSync: () => store,
    saveAssignments: (doc: { attributeName: string; attributeValue: string }) => {
      store[`${doc.attributeName}||${doc.attributeValue}`] = doc;
      return Promise.resolve();
    },
  };
  const exposures: Exposure[] = [];
  const engine = new FlagsEngine({
    sdk: 'flags-core-test',
    sdkVersion: '0.0.0',
    onExposure: (e) => exposures.push(e),
    stickyBucketService: service,
  });
  expect(engine.setPayload(payload)).toEqual({ ok: true });
  const scope = engine.scope({
    ids: { visitorId: unit },
    sticky: true,
    tracking: true,
    source: 'browser',
  });
  return scope.getVariant('AB-14');
}

describe('dt10-phase-rebucket with a saved sticky assignment', () => {
  const s = loadFlagScenarios('core').find((x) => x.name === 'dt10-phase-rebucket');
  if (!s) throw new Error('dt10-phase-rebucket.json is missing');
  const unit = s.identity?.anonymousId as string;
  const payload = s.payload as { features: Record<string, { rules: Rule[] }> };
  const withVersion = (v: number): unknown => {
    const copy = structuredClone(payload);
    (copy.features['new-checkout']?.rules[0] as Rule).bucketVersion = v;
    return copy;
  };
  const saved = { 'AB-14__1': 'B' };

  it('the vector is a phase 2 rule that opts in to sticky bucketing', () => {
    const rule = payload.features['new-checkout']?.rules[0] as Rule;
    expect(rule.bucketVersion).toBe(2);
    expect(rule.disableStickyBucketing).toBe(false);
  });
  it('re-buckets into arm A in phase 2 (bucketVersion 2)', () => {
    expect(variantFor(withVersion(2), unit, saved)).toBe('A');
  });
  it('keeps arm B from the sticky store when the bucket version has not changed', () => {
    expect(variantFor(withVersion(1), unit, saved)).toBe('B');
  });
});
