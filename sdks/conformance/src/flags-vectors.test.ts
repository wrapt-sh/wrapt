import { describe, expect, it } from 'vitest';
import {
  assignmentId,
  generatePolicyKey,
  loadAssignmentVectors,
  loadFlagScenarios,
  loadPolicyModes,
  loadPolicyVectors,
  policyShapeError,
  signJws,
  signPolicy,
  validateAssignmentVectors,
  validateFlagScenario,
  validatePolicyModes,
  validatePolicyVectors,
  verifyPolicyJws,
  type PolicyDocument,
} from './flags-vectors.ts';

function first<T>(xs: T[]): T {
  const x = xs[0];
  if (x === undefined) throw new Error('empty');
  return x;
}

describe('assignment vectors', () => {
  it('load and validate', () => {
    const v = loadAssignmentVectors();
    expect(v.count).toBe(100000);
    expect(v.cases.length).toBeGreaterThanOrEqual(5);
    expect(assignmentId(first(v.cases), 42)).toBe('018f2b6c-0000-7000-8000-000000000042');
  });
  it('rejects broken files', () => {
    const v = loadAssignmentVectors();
    const clone = () => JSON.parse(JSON.stringify(v)) as typeof v;
    const a = clone();
    first(a.cases).counts = [1, 2, 3];
    expect(() => validateAssignmentVectors(a)).toThrow(/counts/);
    const b = clone();
    first(b.cases).sha256 = 'zz';
    expect(() => validateAssignmentVectors(b)).toThrow(/sha256/);
    const c = clone();
    first(c.cases).sample = 'x';
    expect(() => validateAssignmentVectors(c)).toThrow(/sample/);
    expect(() => validateAssignmentVectors([])).toThrow();
  });
});

describe('flag scenarios', () => {
  it('load, validate and filter by target', () => {
    const all = loadFlagScenarios();
    expect(all.length).toBeGreaterThanOrEqual(12);
    expect(new Set(all.map((s) => s.name)).size).toBe(all.length);
    const web = loadFlagScenarios('web');
    expect(web.length).toBeGreaterThan(0);
    for (const s of web) expect(s.targets).toContain('web');
    expect(loadFlagScenarios('go').length).toBeGreaterThan(5);
  });
  it('covers the cases the plan names', () => {
    const names = loadFlagScenarios().map((s) => s.name);
    for (const n of [
      'two-arm-exposure',
      'dedupe-repeated-use',
      'condition-miss',
      'coverage-miss',
      'namespace-miss',
      'missing-hash-attribute',
      'non-ascii-user-id',
      'forced-variant-no-exposure',
      'kill-switch-force-rule',
      'invalid-rule-dropped',
      'user-unit',
      'account-unit',
      'hint-mismatch',
    ]) {
      expect(names).toContain(n);
    }
  });
  it('validates the shape', () => {
    const ok = {
      name: 'x',
      targets: ['core'],
      payload: { format: 1 },
      calls: [{ method: 'isOn', args: ['f'] }],
      expect: { exposures: [] },
    };
    expect(validateFlagScenario(ok, 'x.json').file).toBe('x.json');
    expect(() => validateFlagScenario({ ...ok, targets: [] }, 'x')).toThrow(/targets/);
    expect(() =>
      validateFlagScenario({ ...ok, calls: [{ method: 'nope', args: [] }] }, 'x'),
    ).toThrow(/method/);
    expect(() =>
      validateFlagScenario({ ...ok, calls: [{ method: 'getValue', args: ['f'] }] }, 'x'),
    ).toThrow(/getValue/);
    expect(() =>
      validateFlagScenario({ ...ok, hint: { assigned: {}, source: 'moon' } }, 'x'),
    ).toThrow(/hint/);
    expect(() =>
      validateFlagScenario({ ...ok, expect: { exposures: [], stats: { nope: 1 } } }, 'x'),
    ).toThrow(/stats/);
    expect(() => validateFlagScenario({ ...ok, identity: { userId: 5 } }, 'x')).toThrow(/identity/);
  });
});

describe('policy vectors', () => {
  const v = loadPolicyVectors();
  it('load and validate', () => {
    expect(Object.keys(v.keys)).toHaveLength(1);
    const reasons = new Set(v.cases.map((c) => (c.expect.ok ? 'ok' : c.expect.reason)));
    expect([...reasons].sort()).toEqual(['alg', 'expired', 'format', 'kid', 'ok', 'signature']);
  });
  it.each(v.cases.map((c) => [c.name, c] as const))('reference verifier agrees: %s', (_name, c) => {
    expect(verifyPolicyJws(c.jws, v.keys, c.now)).toEqual(c.expect);
  });
  it('rejects broken files', () => {
    expect(() => validatePolicyVectors({}, v.cases)).toThrow(/public-keys/);
    expect(() => validatePolicyVectors({ k: 'abc' }, v.cases)).toThrow(/32 bytes/);
    expect(() =>
      validatePolicyVectors(v.keys, [
        { name: 'a', jws: 'x', now: 1, expect: { ok: false, reason: 'boom' } },
      ]),
    ).toThrow(/reason/);
  });
  it('policyShapeError mirrors ADR-0068', () => {
    const ok: PolicyDocument = {
      version: 0,
      issued_at: 1,
      expires_at: 2,
      default_mode: 'full',
      modes: { DE: 'consent_required' },
      consent_cookie: '_hx_consent',
    };
    expect(policyShapeError(ok)).toBeUndefined();
    expect(policyShapeError({ ...ok, version: 1.5 })).toBe('version');
    expect(policyShapeError({ ...ok, modes: { DE: 'x' } })).toBe('modes.DE');
  });
});

describe('policy mode vectors', () => {
  const cases = loadPolicyModes();
  it('cover the known and the unknown country values', () => {
    const values = new Set(cases.map((c) => c.country));
    for (const v of [null, '', 'XX', 'zz', 'T1', 'USA', 'de', ' DE ']) expect(values).toContain(v);
    expect(new Set(cases.map((c) => c.mode)).size).toBe(3);
  });
  it('give one mode per policy when the country is unknown', () => {
    const unknown = new Map<string, Set<string>>();
    for (const c of cases) {
      if (c.country !== null && !/^(|XX|ZZ|T1)$/i.test(c.country)) continue;
      const key = JSON.stringify(c.policy);
      unknown.set(key, (unknown.get(key) ?? new Set()).add(c.mode));
    }
    expect(unknown.size).toBeGreaterThanOrEqual(5);
    for (const modes of unknown.values()) expect(modes.size).toBe(1);
  });
  it('rejects broken files', () => {
    const ok = {
      name: 'a',
      policy: { default_mode: 'full', modes: {} },
      country: null,
      mode: 'full',
    };
    expect(validatePolicyModes([ok])).toHaveLength(1);
    expect(() => validatePolicyModes([])).toThrow(/non-empty/);
    expect(() => validatePolicyModes([ok, ok])).toThrow(/name/);
    expect(() => validatePolicyModes([{ ...ok, country: undefined }])).toThrow(/country/);
    expect(() => validatePolicyModes([{ ...ok, mode: 'maybe' }])).toThrow(/mode/);
    expect(() => validatePolicyModes([{ ...ok, policy: { modes: {} } }])).toThrow(/default_mode/);
    expect(() =>
      validatePolicyModes([{ ...ok, policy: { default_mode: 'full', modes: { de: 'full' } } }]),
    ).toThrow(/modes\.de/);
  });
});

describe('runtime policy keys', () => {
  it('signPolicy output verifies with the generated key and not with another', () => {
    const k = generatePolicyKey();
    const other = generatePolicyKey();
    const policy: PolicyDocument = {
      version: 1,
      issued_at: 100,
      expires_at: 200,
      default_mode: 'consent_required',
      modes: {},
      consent_cookie: '_hx_consent',
    };
    const token = signPolicy(policy, { kid: 'rt', privateKey: k.privateKey });
    expect(verifyPolicyJws(token, { rt: k.publicKey }, 150)).toEqual({ ok: true, policy });
    expect(verifyPolicyJws(token, { rt: other.publicKey }, 150)).toEqual({
      ok: false,
      reason: 'signature',
    });
    expect(verifyPolicyJws(token, { rt: k.publicKey }, 200)).toEqual({
      ok: false,
      reason: 'expired',
    });
    expect(
      verifyPolicyJws(signJws({ alg: 'none', kid: 'rt' }, '{}', undefined), { rt: k.publicKey }, 1),
    ).toEqual({ ok: false, reason: 'alg' });
  });
});
