/** Loader and hand-written validation for the golden vectors (server and web). */

import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

export type Target = 'core' | 'node' | 'go' | 'web';
export const TARGETS: readonly Target[] = ['core', 'node', 'go', 'web'];
export const SERVER_METHODS = ['track', 'page', 'identify', 'group', 'alias'] as const;
export type ServerMethod = (typeof SERVER_METHODS)[number];
export const WEB_METHODS = [
  'track',
  'page',
  'identify',
  'group',
  'consent',
  'reset',
  'flush',
] as const;
export type WebMethod = (typeof WEB_METHODS)[number];

export interface ServerVector {
  file: string;
  name: string;
  targets: Target[];
  config: {
    writeKey: string;
    release?: string;
    environment?: string;
    namespace?: string;
    groups?: Record<string, string>;
  };
  calls: { method: ServerMethod; args: Record<string, unknown> }[];
  expect: { messages: unknown[]; dropped?: number };
}

export interface WebVector {
  file: string;
  name: string;
  targets: Target[];
  policy: { mode: 'consent_required' | 'exempt_measurement' | 'full'; version: number };
  config?: { mode?: 'web' | 'app'; release?: string; environment?: string; namespace?: string };
  page?: { url?: string; cookies?: Record<string, string>; gpc?: boolean };
  calls: { method: WebMethod; args: unknown[] }[];
  expect: { messages: unknown[]; match?: 'exact' | 'contains' };
}

const here = fileURLToPath(new URL('.', import.meta.url));
export const VECTORS_DIR = join(here, '..', 'vectors');

type Obj = Record<string, unknown>;
function isObj(v: unknown): v is Obj {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}
function bad(file: string, msg: string): never {
  throw new Error(`vector ${file}: ${msg}`);
}

function validateCommon(v: unknown, file: string): Obj {
  if (!isObj(v)) return bad(file, 'must be an object');
  if (typeof v.name !== 'string' || v.name === '') bad(file, 'name must be a non-empty string');
  if (
    !Array.isArray(v.targets) ||
    v.targets.length === 0 ||
    !v.targets.every((t) => (TARGETS as readonly unknown[]).includes(t))
  ) {
    bad(file, `targets must be a non-empty list of ${TARGETS.join(', ')}`);
  }
  if (!isObj(v.expect) || !Array.isArray(v.expect.messages)) {
    bad(file, 'expect.messages must be an array');
  }
  return v;
}

export function validateServerVector(v: unknown, file: string): ServerVector {
  const o = validateCommon(v, file);
  if (!isObj(o.config) || typeof o.config.writeKey !== 'string' || o.config.writeKey === '') {
    bad(file, 'config.writeKey must be a non-empty string');
  }
  for (const k of ['release', 'environment', 'namespace']) {
    if (o.config[k] !== undefined && typeof o.config[k] !== 'string')
      bad(file, `config.${k} must be a string`);
  }
  if (o.config.groups !== undefined && !isObj(o.config.groups))
    bad(file, 'config.groups must be an object');
  if (!Array.isArray(o.calls) || o.calls.length === 0) bad(file, 'calls must be a non-empty array');
  for (const [i, c] of o.calls.entries()) {
    if (!isObj(c) || !(SERVER_METHODS as readonly unknown[]).includes(c.method)) {
      bad(file, `calls[${i}].method must be one of ${SERVER_METHODS.join(', ')}`);
    }
    if (!isObj(c.args)) bad(file, `calls[${i}].args must be an object`);
  }
  const exp = o.expect as Obj;
  if (
    exp.dropped !== undefined &&
    (!Number.isInteger(exp.dropped) || (exp.dropped as number) < 0)
  ) {
    bad(file, 'expect.dropped must be a non-negative integer');
  }
  return { ...(o as unknown as Omit<ServerVector, 'file'>), file };
}

export function validateWebVector(v: unknown, file: string): WebVector {
  const o = validateCommon(v, file);
  if (!(o.targets as unknown[]).includes('web')) bad(file, 'targets must include web');
  if (
    !isObj(o.policy) ||
    !['consent_required', 'exempt_measurement', 'full'].includes(o.policy.mode as string) ||
    !Number.isInteger(o.policy.version)
  ) {
    bad(file, 'policy must be {mode: consent_required|exempt_measurement|full, version: integer}');
  }
  if (o.config !== undefined && !isObj(o.config)) bad(file, 'config must be an object');
  if (o.page !== undefined && !isObj(o.page)) bad(file, 'page must be an object');
  if (!Array.isArray(o.calls)) bad(file, 'calls must be an array');
  for (const [i, c] of o.calls.entries()) {
    if (!isObj(c) || !(WEB_METHODS as readonly unknown[]).includes(c.method)) {
      bad(file, `calls[${i}].method must be one of ${WEB_METHODS.join(', ')}`);
    }
    if (!Array.isArray(c.args)) bad(file, `calls[${i}].args must be an array (positional)`);
  }
  const m = (o.expect as Obj).match;
  if (m !== undefined && m !== 'exact' && m !== 'contains')
    bad(file, 'expect.match must be exact or contains');
  return { ...(o as unknown as Omit<WebVector, 'file'>), file };
}

/** Replaces `{"$repeat": [text, count]}` by the repeated string, anywhere in a value (call args). */
export function expandRepeats(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(expandRepeats);
  if (isObj(v)) {
    const keys = Object.keys(v);
    if (keys.length === 1 && keys[0] === '$repeat') {
      const r = v.$repeat;
      if (Array.isArray(r) && typeof r[0] === 'string' && Number.isInteger(r[1])) {
        return r[0].repeat(r[1] as number);
      }
      throw new Error('$repeat must be [string, integer]');
    }
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, expandRepeats(x)]));
  }
  return v;
}

function readDir(dir: string): { file: string; json: unknown }[] {
  return readdirSync(dir)
    .filter((f) => f.endsWith('.json'))
    .sort()
    .map((f) => ({ file: f, json: JSON.parse(readFileSync(join(dir, f), 'utf8')) as unknown }));
}

/** All server vectors, optionally only those that list `target`. `$repeat` is expanded in args. */
export function loadServerVectors(
  target?: Target,
  dir = join(VECTORS_DIR, 'server'),
): ServerVector[] {
  return readDir(dir)
    .map(({ file, json }) => validateServerVector(json, file))
    .filter((v) => target === undefined || v.targets.includes(target))
    .map((v) => ({
      ...v,
      calls: v.calls.map((c) => ({ ...c, args: expandRepeats(c.args) as Record<string, unknown> })),
    }));
}

export function loadWebVectors(dir = join(VECTORS_DIR, 'web')): WebVector[] {
  return readDir(dir).map(({ file, json }) => validateWebVector(json, file));
}
