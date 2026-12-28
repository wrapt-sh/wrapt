/** Loaders (hand-written validation) for the flags vectors: assignment, scenarios, policy. */

import {
  createPrivateKey,
  createPublicKey,
  generateKeyPairSync,
  sign,
  verify,
  type KeyObject,
} from 'node:crypto';
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { TARGETS, VECTORS_DIR, type Target } from './vectors.ts';

type Obj = Record<string, unknown>;
function isObj(v: unknown): v is Obj {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}
function bad(file: string, msg: string): never {
  throw new Error(`flags vector ${file}: ${msg}`);
}
function readJson(path: string): unknown {
  return JSON.parse(readFileSync(path, 'utf8')) as unknown;
}

export const FLAGS_DIR = join(VECTORS_DIR, 'flags');

// ---------------------------------------------------------------- assignment

export interface AssignmentCase {
  name: string;
  hash_attribute: 'visitor_id' | 'user_id' | 'account_id';
  id_prefix: string;
  experiment: {
    key: string;
    seed: string;
    hashVersion: number;
    weights: number[];
    coverage: number;
    namespace: [string, number, number] | null;
  };
  /** Units per variation, then the count of units not in the experiment. */
  counts: number[];
  sha256: string;
  sample: string;
}
export interface AssignmentVectors {
  description: string;
  count: number;
  cases: AssignmentCase[];
}

export function validateAssignmentVectors(v: unknown, file = 'assignment.json'): AssignmentVectors {
  if (!isObj(v)) return bad(file, 'must be an object');
  if (typeof v.description !== 'string') bad(file, 'description must be a string');
  if (!Number.isInteger(v.count) || (v.count as number) <= 0)
    bad(file, 'count must be a positive integer');
  if (!Array.isArray(v.cases) || v.cases.length === 0) bad(file, 'cases must be a non-empty array');
  const count = v.count as number;
  const names = new Set<string>();
  for (const [i, c] of v.cases.entries()) {
    const at = `cases[${i}]`;
    if (!isObj(c)) return bad(file, `${at} must be an object`);
    if (typeof c.name !== 'string' || c.name === '' || names.has(c.name))
      bad(file, `${at}.name must be unique`);
    names.add(c.name);
    if (!['visitor_id', 'user_id', 'account_id'].includes(c.hash_attribute as string))
      bad(file, `${at}.hash_attribute invalid`);
    if (typeof c.id_prefix !== 'string') bad(file, `${at}.id_prefix must be a string`);
    const e = c.experiment;
    if (!isObj(e)) return bad(file, `${at}.experiment must be an object`);
    if (typeof e.key !== 'string' || typeof e.seed !== 'string')
      bad(file, `${at}.experiment key/seed`);
    if (e.hashVersion !== 2) bad(file, `${at}.experiment.hashVersion must be 2`);
    if (
      !Array.isArray(e.weights) ||
      e.weights.length < 2 ||
      e.weights.length > 4 ||
      !e.weights.every((w) => typeof w === 'number')
    )
      bad(file, `${at}.experiment.weights must be 2 to 4 numbers`);
    if (typeof e.coverage !== 'number' || e.coverage < 0 || e.coverage > 1)
      bad(file, `${at}.experiment.coverage must be in [0, 1]`);
    if (
      e.namespace !== null &&
      !(
        Array.isArray(e.namespace) &&
        e.namespace.length === 3 &&
        typeof e.namespace[0] === 'string' &&
        typeof e.namespace[1] === 'number' &&
        typeof e.namespace[2] === 'number'
      )
    )
      bad(file, `${at}.experiment.namespace must be null or [id, start, end]`);
    const n = e.weights.length;
    if (
      !Array.isArray(c.counts) ||
      c.counts.length !== n + 1 ||
      !c.counts.every((x) => Number.isInteger(x)) ||
      (c.counts as number[]).reduce((a, b) => a + b, 0) !== count
    )
      bad(file, `${at}.counts must be ${n + 1} integers summing to count`);
    if (typeof c.sha256 !== 'string' || !/^[0-9a-f]{64}$/.test(c.sha256))
      bad(file, `${at}.sha256 invalid`);
    if (typeof c.sample !== 'string' || c.sample.length !== Math.min(1000, count))
      bad(file, `${at}.sample must be the first ${Math.min(1000, count)} characters`);
  }
  return v as unknown as AssignmentVectors;
}

export function loadAssignmentVectors(
  path = join(FLAGS_DIR, 'assignment.json'),
): AssignmentVectors {
  return validateAssignmentVectors(readJson(path), path);
}

/** The id of unit `i` in an assignment case. */
export function assignmentId(c: Pick<AssignmentCase, 'id_prefix'>, i: number): string {
  return c.id_prefix + String(i).padStart(12, '0');
}

// ----------------------------------------------------------------- scenarios

export const FLAG_METHODS = ['isOn', 'getValue', 'getVariant', 'track'] as const;
export type FlagMethod = (typeof FLAG_METHODS)[number];

export interface FlagScenario {
  file: string;
  name: string;
  targets: Target[];
  payload: unknown;
  identity?: { userId?: string; anonymousId?: string; accountId?: string };
  attributes?: Record<string, unknown>;
  /** Experiment key to variation key (QA forcing). */
  force?: Record<string, string>;
  hint?: { assigned: Record<string, string>; source: 'browser' | 'server' | 'edge' };
  /** Default `server`. */
  source?: 'browser' | 'server' | 'edge';
  /** Default true. */
  tracking?: boolean;
  calls: { method: FlagMethod; args: unknown[]; expect?: unknown }[];
  expect: {
    /** Exposure properties; `sdk` and `sdk_version` may be the string "<any>". */
    exposures: Record<string, unknown>[];
    stats?: Record<string, number>;
  };
}

const STATS_KEYS = [
  'exposures',
  'deduped',
  'missingHashAttribute',
  'invalidUnitId',
  'invalidRules',
  'payloadErrors',
  'handoffMismatch',
];
const SOURCES = ['browser', 'server', 'edge'];

export function validateFlagScenario(v: unknown, file: string): FlagScenario {
  if (!isObj(v)) return bad(file, 'must be an object');
  if (typeof v.name !== 'string' || v.name === '') bad(file, 'name must be a non-empty string');
  if (
    !Array.isArray(v.targets) ||
    v.targets.length === 0 ||
    !v.targets.every((t) => (TARGETS as readonly unknown[]).includes(t))
  )
    bad(file, `targets must be a non-empty list of ${TARGETS.join(', ')}`);
  if (!isObj(v.payload)) bad(file, 'payload must be an object');
  if (v.identity !== undefined) {
    if (!isObj(v.identity)) bad(file, 'identity must be an object');
    for (const [k, x] of Object.entries(v.identity)) {
      if (!['userId', 'anonymousId', 'accountId'].includes(k) || typeof x !== 'string')
        bad(file, `identity.${k} invalid`);
    }
  }
  if (v.attributes !== undefined && !isObj(v.attributes)) bad(file, 'attributes must be an object');
  if (v.force !== undefined) {
    if (!isObj(v.force) || !Object.values(v.force).every((x) => typeof x === 'string'))
      bad(file, 'force must map experiment keys to variation keys');
  }
  if (v.hint !== undefined) {
    if (
      !isObj(v.hint) ||
      !isObj(v.hint.assigned) ||
      !Object.values(v.hint.assigned).every((x) => typeof x === 'string') ||
      !SOURCES.includes(v.hint.source as string)
    )
      bad(file, 'hint must be {assigned: {exp: variation}, source}');
  }
  if (v.source !== undefined && !SOURCES.includes(v.source as string)) bad(file, 'source invalid');
  if (v.tracking !== undefined && typeof v.tracking !== 'boolean')
    bad(file, 'tracking must be a boolean');
  if (!Array.isArray(v.calls) || v.calls.length === 0) bad(file, 'calls must be a non-empty array');
  for (const [i, c] of v.calls.entries()) {
    if (!isObj(c) || !(FLAG_METHODS as readonly unknown[]).includes(c.method))
      bad(file, `calls[${i}].method must be one of ${FLAG_METHODS.join(', ')}`);
    if (!Array.isArray(c.args) || typeof c.args[0] !== 'string')
      bad(file, `calls[${i}].args must start with a key string`);
    if (c.method === 'getValue' && c.args.length !== 2)
      bad(file, `calls[${i}] getValue needs [key, fallback]`);
  }
  if (!isObj(v.expect) || !Array.isArray(v.expect.exposures))
    bad(file, 'expect.exposures must be an array');
  for (const [i, e] of v.expect.exposures.entries()) {
    if (!isObj(e) || typeof e.experiment_key !== 'string')
      bad(file, `expect.exposures[${i}] invalid`);
  }
  if (v.expect.stats !== undefined) {
    if (
      !isObj(v.expect.stats) ||
      !Object.entries(v.expect.stats).every(
        ([k, n]) => STATS_KEYS.includes(k) && Number.isInteger(n),
      )
    )
      bad(file, `expect.stats keys must be among ${STATS_KEYS.join(', ')} with integer values`);
  }
  return { ...(v as unknown as Omit<FlagScenario, 'file'>), file };
}

export function loadFlagScenarios(
  target?: Target,
  dir = join(FLAGS_DIR, 'scenarios'),
): FlagScenario[] {
  const out = readdirSync(dir)
    .filter((f) => f.endsWith('.json'))
    .sort()
    .map((f) => validateFlagScenario(readJson(join(dir, f)), f));
  const names = new Set<string>();
  for (const s of out) {
    if (names.has(s.name)) throw new Error(`duplicate flags scenario name ${s.name}`);
    names.add(s.name);
  }
  return out.filter((s) => target === undefined || s.targets.includes(target));
}

// -------------------------------------------------------------------- policy

export const POLICY_MODES = ['consent_required', 'exempt_measurement', 'full'] as const;
export interface PolicyDocument {
  version: number;
  issued_at: number;
  expires_at: number;
  default_mode: (typeof POLICY_MODES)[number];
  modes: Record<string, (typeof POLICY_MODES)[number]>;
  consent_cookie: string;
}
export const POLICY_REASONS = ['signature', 'kid', 'alg', 'expired', 'format'] as const;
export type PolicyReason = (typeof POLICY_REASONS)[number];

export interface PolicyCase {
  name: string;
  jws: string;
  /** Unix seconds. */
  now: number;
  expect: { ok: true; policy: PolicyDocument } | { ok: false; reason: PolicyReason };
}
export interface PolicyVectors {
  /** kid to base64url raw 32-byte Ed25519 public key. */
  keys: Record<string, string>;
  cases: PolicyCase[];
}

const B64URL = /^[A-Za-z0-9_-]+$/;

/** The ADR-0068 policy document shape; returns a message when invalid. */
export function policyShapeError(p: unknown): string | undefined {
  if (!isObj(p)) return 'policy must be an object';
  if (!Number.isInteger(p.version) || (p.version as number) < 0) return 'version';
  if (!Number.isInteger(p.issued_at)) return 'issued_at';
  if (!Number.isInteger(p.expires_at)) return 'expires_at';
  if (!(POLICY_MODES as readonly unknown[]).includes(p.default_mode)) return 'default_mode';
  if (!isObj(p.modes)) return 'modes';
  for (const [cc, m] of Object.entries(p.modes)) {
    if (!/^[A-Z]{2}$/.test(cc)) return `modes.${cc}`;
    if (!(POLICY_MODES as readonly unknown[]).includes(m)) return `modes.${cc}`;
  }
  if (typeof p.consent_cookie !== 'string' || p.consent_cookie === '') return 'consent_cookie';
  return undefined;
}

export function validatePolicyVectors(
  keys: unknown,
  cases: unknown,
  file = 'policy',
): PolicyVectors {
  if (!isObj(keys) || Object.keys(keys).length === 0)
    return bad(file, 'public-keys.json must be a non-empty object');
  for (const [kid, k] of Object.entries(keys)) {
    if (typeof k !== 'string' || !B64URL.test(k) || Buffer.from(k, 'base64url').length !== 32)
      bad(file, `public key ${kid} must be base64url of 32 bytes`);
  }
  if (!Array.isArray(cases) || cases.length === 0)
    return bad(file, 'cases.json must be a non-empty array');
  const names = new Set<string>();
  const jwsOf: string[] = [];
  for (const [i, c] of cases.entries()) {
    if (!isObj(c) || typeof c.name !== 'string' || names.has(c.name))
      return bad(file, `cases[${i}].name`);
    names.add(c.name);
    // The file stores each token as its "." segments (so no compact JWS sits in the repo);
    // callers see the joined `jws`. An in-memory case that already has `jws` is accepted too.
    if (Array.isArray(c.jws_segments)) {
      if (!c.jws_segments.every((x: unknown) => typeof x === 'string'))
        bad(file, `cases[${i}].jws_segments must be an array of strings`);
      jwsOf[i] = c.jws_segments.join('.');
    } else if (typeof c.jws === 'string') {
      jwsOf[i] = c.jws;
    } else {
      bad(file, `cases[${i}].jws_segments must be an array of strings`);
    }
    if (!Number.isInteger(c.now)) bad(file, `cases[${i}].now must be an integer`);
    if (!isObj(c.expect) || typeof c.expect.ok !== 'boolean')
      return bad(file, `cases[${i}].expect.ok`);
    if (c.expect.ok) {
      const e = policyShapeError(c.expect.policy);
      if (e) bad(file, `cases[${i}].expect.policy: ${e}`);
    } else if (!(POLICY_REASONS as readonly unknown[]).includes(c.expect.reason)) {
      bad(file, `cases[${i}].expect.reason must be one of ${POLICY_REASONS.join(', ')}`);
    }
  }
  return {
    keys: keys as Record<string, string>,
    cases: (cases as Record<string, unknown>[]).map((c, i) => {
      const rest = { ...c };
      delete rest.jws_segments;
      return { ...rest, jws: jwsOf[i] } as unknown as PolicyCase;
    }),
  };
}

export function loadPolicyVectors(dir = join(FLAGS_DIR, 'policy')): PolicyVectors {
  return validatePolicyVectors(
    readJson(join(dir, 'public-keys.json')),
    readJson(join(dir, 'cases.json')),
    dir,
  );
}

/** Which mode a policy gives for a country value: an unknown country gets the strictest one. */
export interface PolicyModeCase {
  name: string;
  /** The two members of the policy document that decide the mode. */
  policy: Pick<PolicyDocument, 'default_mode' | 'modes'>;
  /** The value of the country header; `null` when the header is absent. */
  country: string | null;
  mode: (typeof POLICY_MODES)[number];
}

export function validatePolicyModes(cases: unknown, file = 'policy/modes.json'): PolicyModeCase[] {
  if (!Array.isArray(cases) || cases.length === 0) return bad(file, 'must be a non-empty array');
  const names = new Set<string>();
  for (const [i, c] of cases.entries()) {
    if (!isObj(c) || typeof c.name !== 'string' || names.has(c.name))
      return bad(file, `cases[${i}].name`);
    names.add(c.name);
    if (!isObj(c.policy)) return bad(file, `cases[${i}].policy must be an object`);
    // The members that do not decide the mode are filled in, so the shape check is the same.
    const doc = { version: 0, issued_at: 0, expires_at: 0, consent_cookie: '_', ...c.policy };
    const e = policyShapeError(doc);
    if (e) bad(file, `cases[${i}].policy: ${e}`);
    if (c.country !== null && typeof c.country !== 'string')
      bad(file, `cases[${i}].country must be a string or null`);
    if (!(POLICY_MODES as readonly unknown[]).includes(c.mode))
      bad(file, `cases[${i}].mode must be one of ${POLICY_MODES.join(', ')}`);
  }
  return cases as PolicyModeCase[];
}

export function loadPolicyModes(dir = join(FLAGS_DIR, 'policy')): PolicyModeCase[] {
  return validatePolicyModes(readJson(join(dir, 'modes.json')), join(dir, 'modes.json'));
}

export interface PolicyKey {
  /** base64url raw 32-byte public key (what `public-keys.json` holds). */
  publicKey: string;
  privateKey: KeyObject;
}

/** A fresh Ed25519 key pair for runtime-key tests. */
export function generatePolicyKey(): PolicyKey {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const jwk = publicKey.export({ format: 'jwk' });
  if (typeof jwk.x !== 'string') throw new Error('no public key');
  return { publicKey: jwk.x, privateKey };
}

/** Rebuilds a public KeyObject from the raw base64url form (for verifiers in tests). */
export function publicKeyObject(raw: string): KeyObject {
  return createPublicKey({ key: { kty: 'OKP', crv: 'Ed25519', x: raw }, format: 'jwk' });
}

export function privateKeyFromPkcs8(pem: string): KeyObject {
  return createPrivateKey(pem);
}

const b64 = (s: string | Buffer): string => Buffer.from(s).toString('base64url');

/** Compact JWS with explicit header and payload text; `alg: none` or a bad signature are possible via the arguments. */
export function signJws(
  header: Record<string, unknown>,
  payloadText: string,
  privateKey: KeyObject | undefined,
): string {
  const signingInput = `${b64(JSON.stringify(header))}.${b64(payloadText)}`;
  const sig = privateKey ? sign(null, Buffer.from(signingInput), privateKey) : Buffer.alloc(0);
  return `${signingInput}.${b64(sig)}`;
}

/** Signs a policy document as `EdDSA` with `kid`. */
export function signPolicy(
  policy: PolicyDocument,
  opts: { kid: string; privateKey: KeyObject },
): string {
  return signJws({ alg: 'EdDSA', kid: opts.kid }, JSON.stringify(policy), opts.privateKey);
}

/**
 * Reference verifier for the policy vectors (and a test oracle for SDK verifiers).
 * Check order: structure and base64url (`format`), `alg` must be `EdDSA`, `kid` must be in the
 * keyring, signature, payload shape (`format`), then `expires_at <= now` (`expired`).
 */
export function verifyPolicyJws(
  token: string,
  keys: Record<string, string>,
  nowSeconds: number,
): PolicyCase['expect'] {
  const parts = token.split('.');
  if (parts.length !== 3 || !parts.every((p) => B64URL.test(p) || p === ''))
    return { ok: false, reason: 'format' };
  const [h, p, s] = parts as [string, string, string];
  let header: unknown;
  try {
    header = JSON.parse(Buffer.from(h, 'base64url').toString('utf8'));
  } catch {
    return { ok: false, reason: 'format' };
  }
  if (!isObj(header)) return { ok: false, reason: 'format' };
  if (header.alg !== 'EdDSA') return { ok: false, reason: 'alg' };
  const raw = typeof header.kid === 'string' ? keys[header.kid] : undefined;
  if (raw === undefined) return { ok: false, reason: 'kid' };
  const good = verify(
    null,
    Buffer.from(`${h}.${p}`),
    publicKeyObject(raw),
    Buffer.from(s, 'base64url'),
  );
  if (!good) return { ok: false, reason: 'signature' };
  let policy: unknown;
  try {
    policy = JSON.parse(Buffer.from(p, 'base64url').toString('utf8'));
  } catch {
    return { ok: false, reason: 'format' };
  }
  if (policyShapeError(policy) !== undefined) return { ok: false, reason: 'format' };
  const doc = policy as PolicyDocument;
  if (doc.expires_at <= nowSeconds) return { ok: false, reason: 'expired' };
  return { ok: true, policy: doc };
}

/**
 * Compares one expected exposure of a scenario with an actual exposure message's properties.
 * Placeholders in the expectation: `sdk` and `sdk_version` may be "<any>"; `source` may be
 * "<runtime>", meaning the runtime's own source (`runtimeSource`: server for Node and Go,
 * browser for the web module, the scenario's `source` for the core engine).
 * Returns a description of the first difference, or undefined when they match.
 */
export function exposureDiff(
  expected: Record<string, unknown>,
  actual: Record<string, unknown>,
  runtimeSource: string,
): string | undefined {
  const keys = new Set([...Object.keys(expected), ...Object.keys(actual)]);
  for (const k of keys) {
    let want = expected[k];
    if ((k === 'sdk' || k === 'sdk_version') && want === '<any>') {
      if (typeof actual[k] !== 'string' || actual[k] === '')
        return `${k}: expected a non-empty string`;
      continue;
    }
    if (k === 'source' && want === '<runtime>') want = runtimeSource;
    if (JSON.stringify(want) !== JSON.stringify(actual[k])) {
      return `${k}: expected ${JSON.stringify(want)}, got ${JSON.stringify(actual[k])}`;
    }
  }
  return undefined;
}
