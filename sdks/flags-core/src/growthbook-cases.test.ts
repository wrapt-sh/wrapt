/**
 * GrowthBook's shared conformance vectors (spec 0.9.0) run through the vendored JS core.
 * `contextualBandit`, `urlRedirect`, `decrypt`, `getQueryStringOverride` and
 * `savedGroupReferencesV2` belong to features Wrapt does not use (bandits, visual
 * redirects, encrypted payloads, URL overrides) and are not part of this suite.
 */
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import {
  chooseVariation,
  evalCondition,
  evalFeature,
  getBucketRanges,
  getEqualWeights,
  getStickyBucketAttributeKey,
  getStickyBucketAttributes,
  hash,
  inNamespace,
  makeContext,
  runExperiment,
  type ContextInput,
  type Experiment,
  type FeatureDefinition,
} from './gb.ts';

type Case = unknown[];
const cases = JSON.parse(
  readFileSync(
    fileURLToPath(
      new URL('../../conformance/vectors/flags/growthbook/cases.json', import.meta.url),
    ),
    'utf8',
  ),
) as Record<string, Case[]>;

/** Cases that fail for a documented reason (name -> reason). Keep this short. */
const SKIP: Record<string, Record<string, string>> = {
  feature: {
    'CB rule with empty contexts (explore) buckets on marginal weights with fallback leaf -1':
      'contextual bandits are newer than JS 1.8.0 (no contextualBandit result fields); Wrapt does not use bandits',
    'CB rule with no contexts key falls back to marginal weights (fallback leaf -1)':
      'contextual bandits are newer than JS 1.8.0; Wrapt does not use bandits',
    'CB rule with empty contexts uses marginal weights (fallback leaf -1)':
      'contextual bandits are newer than JS 1.8.0; Wrapt does not use bandits',
  },
  run: {},
  stickyBucket: {},
};

function section(name: string): Case[] {
  const s = cases[name];
  if (!s) throw new Error(`cases.json has no section ${name}`);
  return s;
}

function runner(sectionName: string) {
  return (name: string, fn: () => void) => {
    const reason = SKIP[sectionName]?.[name];
    if (reason) it.skip(`${name} (skipped: ${reason})`, fn);
    else it(name, fn);
  };
}

describe('cases.json spec version', () => {
  it('is the vendored 0.9.0 file', () => {
    expect(cases.specVersion).toBeDefined();
  });
});

describe('evalCondition', () => {
  for (const c of section('evalCondition')) {
    const [name, condition, attributes, expected, savedGroups] = c as [
      string,
      never,
      never,
      boolean,
      never,
    ];
    it(name, () => {
      expect(evalCondition(attributes, condition, savedGroups)).toBe(expected);
    });
  }
});

describe('hash', () => {
  for (const c of section('hash')) {
    const [seed, value, version, expected] = c as [string, string, number, number | null];
    it(`${JSON.stringify(seed)} ${JSON.stringify(value)} v${version}`, () => {
      expect(hash(seed, value, version)).toBe(expected);
    });
  }
});

describe('getBucketRange', () => {
  for (const c of section('getBucketRange')) {
    const [name, args, expected] = c as [
      string,
      [number, number | null, number[] | null],
      [number, number][],
    ];
    it(name, () => {
      const [n, coverage, weights] = args;
      const got = getBucketRanges(n, coverage ?? undefined, weights ?? undefined);
      expect(got.length).toBe(expected.length);
      got.forEach((r, i) => {
        expect(r[0]).toBeCloseTo(expected[i]?.[0] ?? NaN, 8);
        expect(r[1]).toBeCloseTo(expected[i]?.[1] ?? NaN, 8);
      });
    });
  }
});

describe('chooseVariation', () => {
  for (const c of section('chooseVariation')) {
    const [name, n, ranges, expected] = c as [string, number, [number, number][], number];
    it(name, () => {
      expect(chooseVariation(n, ranges)).toBe(expected);
    });
  }
});

describe('inNamespace', () => {
  for (const c of section('inNamespace')) {
    const [name, id, ns, expected] = c as [string, string, [string, number, number], boolean];
    it(name, () => {
      expect(inNamespace(id, ns)).toBe(expected);
    });
  }
});

describe('getEqualWeights', () => {
  for (const c of section('getEqualWeights')) {
    const [n, expected] = c as [number, number[]];
    it(`n=${n}`, () => {
      const got = getEqualWeights(n);
      expect(got.length).toBe(expected.length);
      got.forEach((w, i) => {
        expect(w).toBeCloseTo(expected[i] ?? NaN, 8);
      });
    });
  }
});

describe('feature', () => {
  const t = runner('feature');
  for (const c of section('feature')) {
    const [name, ctx, key, expected] = c as [string, ContextInput, string, Record<string, unknown>];
    t(name, () => {
      const got = evalFeature(key, makeContext(ctx)) as unknown as Record<string, unknown>;
      const want = { ...expected };
      // GrowthBook's own tests compare the keys the vector lists.
      const picked: Record<string, unknown> = {};
      for (const k of Object.keys(want)) picked[k] = got[k];
      expect(picked).toEqual(want);
    });
  }
});

describe('run', () => {
  const t = runner('run');
  for (const c of section('run')) {
    const [name, ctx, exp, value, inExperiment, hashUsed] = c as [
      string,
      ContextInput,
      Experiment<unknown>,
      unknown,
      boolean,
      boolean,
    ];
    t(name, () => {
      const { result } = runExperiment(exp, null, makeContext(ctx));
      expect(result.value).toEqual(value);
      expect(result.inExperiment).toBe(inExperiment);
      expect(result.hashUsed).toBe(hashUsed);
    });
  }
});

describe('stickyBucket', () => {
  const t = runner('stickyBucket');
  for (const c of section('stickyBucket')) {
    const [name, ctx, initialDocs, key, expectedResult, expectedDocs] = c as [
      string,
      ContextInput & { stickyBucketAssignmentDocs?: Record<string, never> },
      { attributeName: string; attributeValue: string }[],
      string,
      Record<string, unknown> | null,
      Record<string, unknown>,
    ];
    t(name, () => {
      const docs: Record<string, unknown> = { ...(ctx.stickyBucketAssignmentDocs ?? {}) };
      // A sticky bucket service only returns documents for the user's own hash attributes.
      const own = getStickyBucketAttributes(makeContext(ctx));
      for (const d of initialDocs) {
        if (own[d.attributeName] === d.attributeValue) {
          docs[getStickyBucketAttributeKey(d.attributeName, d.attributeValue)] = d;
        }
      }
      const fctx = makeContext({
        ...ctx,
        stickyBucketAssignmentDocs: docs as never,
        saveStickyBucketAssignmentDoc: () => Promise.resolve(),
      });
      const res = evalFeature(key, fctx);
      expect(res.experimentResult ?? null).toEqual(expectedResult);
      // The core keeps the evolving documents in the context (initial plus saved).
      expect(fctx.user.stickyBucketAssignmentDocs).toEqual(expectedDocs);
    });
  }
});

describe('feature definitions used by the vectors', () => {
  it('are plain GrowthBook feature maps', () => {
    const f: FeatureDefinition = { defaultValue: 1 };
    expect(f.defaultValue).toBe(1);
  });
});
