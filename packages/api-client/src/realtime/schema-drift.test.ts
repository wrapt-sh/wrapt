/**
 * Drift test between the Rust protocol schema and this package's hand-written frame types
 * (KR8 plan D4, ADR-0021 "As implemented").
 *
 * `crates/platform/realtime/ws-schema.json` is exported from the Rust frame types by
 * `cargo xtask ws-schema`. The client's types in `protocol.ts` are deliberately more tolerant than
 * the server's output (fields the server always sends are optional, unknown `t` and `op` values are
 * tolerated), so they are not generated; this test enforces the compatibility relation instead:
 *
 * - the property names of every frame (per `t`, and per `system.kind`) are the same;
 * - the field manifests below are tied to `protocol.ts` by the type system (`pnpm typecheck` fails
 *   when a manifest and its TypeScript type differ), so the comparison with the schema is a
 *   comparison with the types;
 * - server frames: every property TypeScript requires is required by the schema (the client never
 *   requires what the server may omit);
 * - client frames: every property the schema requires is required in TypeScript (the client always
 *   sends what the server needs);
 * - JSON types agree;
 * - close codes and `MAX_SUBSCRIPTIONS` equal the schema's tables;
 * - every builder of `testing/frames.ts`, every ADR-0005 example and every frame the real client
 *   sends validates against the schema, with a small validator for the subset `schemars` emits.
 */
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RealtimeClient } from './client.ts';
import {
  CLOSE_AUTH_ENDED,
  CLOSE_RESTART,
  CLOSE_SLOW_CONSUMER,
  MAX_SUBSCRIPTIONS,
  type Actor,
  type ChangeFrame,
  type ChangeOp,
  type ChunkFrame,
  type ClientFrame,
  type ClientPresenceFrame,
  type ErrorFrame,
  type GapFrame,
  type HelloFrame,
  type MaintenanceSystemFrame,
  type MoveSystemFrame,
  type NotifyFrame,
  type PingFrame,
  type PongFrame,
  type PresenceEntry,
  type ReconnectFrame,
  type ReleaseSystemFrame,
  type ResyncFrame,
  type ServerFrame,
  type ServerPresenceFrame,
  type SubFrame,
  type SubSpec,
  type UnsubFrame,
  type WelcomeFrame,
} from './protocol.ts';
import {
  changeFrame,
  chunkFrame,
  createMockRealtimeServer,
  errorFrame,
  gapFrame,
  linkChangeFrame,
  maintenanceFrame,
  moveFrame,
  notifyFrame,
  pongFrame,
  presenceFrame,
  reconnectFrame,
  releaseFrame,
  resyncFrame,
  welcomeFrame,
} from './testing/index.ts';

// ---- the export ---------------------------------------------------------------------------

/** The Rust export is the authority. Read at run time, like the refs grammar export. */
const EXPORT_PATH = resolve(
  import.meta.dirname,
  '../../../../crates/platform/realtime/ws-schema.json',
);
const exported: unknown = JSON.parse(readFileSync(EXPORT_PATH, 'utf8'));

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => typeof v === 'object' && v !== null && !Array.isArray(v);

function asObj(v: unknown, what: string): Obj {
  if (!isObj(v)) throw new Error(`${what} is not an object`);
  return v;
}
function asStrings(v: unknown, what: string): string[] {
  if (!Array.isArray(v) || !v.every((s): s is string => typeof s === 'string'))
    throw new Error(`${what} is not an array of strings`);
  return v;
}

const root = asObj(exported, 'the export');
const defs = asObj(root['$defs'], '$defs');

function deref(ref: unknown): unknown {
  if (typeof ref !== 'string' || !ref.startsWith('#/$defs/'))
    throw new Error(`unsupported $ref ${String(ref)}`);
  const name = ref.slice('#/$defs/'.length);
  if (!(name in defs)) throw new Error(`$ref to an unknown definition ${name}`);
  return defs[name];
}

// ---- a validator for the subset schemars emits --------------------------------------------

const KEYWORDS = new Set([
  '$ref',
  'type',
  'const',
  'enum',
  'properties',
  'required',
  'items',
  'oneOf',
  'anyOf',
  'allOf',
  'minimum',
]);
const ANNOTATIONS = new Set(['description', 'title', 'format', '$comment', 'default', 'examples']);

function hasType(value: unknown, type: unknown): boolean {
  switch (type) {
    case 'string':
      return typeof value === 'string';
    case 'integer':
      return typeof value === 'number' && Number.isInteger(value);
    case 'number':
      return typeof value === 'number' && Number.isFinite(value);
    case 'boolean':
      return typeof value === 'boolean';
    case 'null':
      return value === null;
    case 'array':
      return Array.isArray(value);
    case 'object':
      return isObj(value);
    default:
      throw new Error(`unsupported type ${String(type)}`);
  }
}

/** Validates `value` against `schema`; returns the problems (empty when valid). Throws on a keyword outside the subset. */
function validate(schema: unknown, value: unknown, path = '$'): string[] {
  if (schema === true) return [];
  if (schema === false) return [`${path}: no value is allowed here`];
  const s = asObj(schema, `schema at ${path}`);
  for (const key of Object.keys(s))
    if (!KEYWORDS.has(key) && !ANNOTATIONS.has(key))
      throw new Error(`${path}: unsupported schema keyword ${key}`);
  const problems: string[] = [];
  if ('$ref' in s) problems.push(...validate(deref(s['$ref']), value, path));
  if ('type' in s) {
    const types: unknown[] = Array.isArray(s['type']) ? s['type'] : [s['type']];
    if (!types.some((t) => hasType(value, t)))
      problems.push(`${path}: expected ${types.map(String).join(' or ')}`);
  }
  if ('const' in s && JSON.stringify(s['const']) !== JSON.stringify(value))
    problems.push(`${path}: expected ${JSON.stringify(s['const'])}`);
  if ('enum' in s) {
    const options = Array.isArray(s['enum']) ? s['enum'] : [];
    if (!options.some((o) => JSON.stringify(o) === JSON.stringify(value)))
      problems.push(`${path}: not one of the allowed values`);
  }
  if (typeof value === 'number' && typeof s['minimum'] === 'number' && value < s['minimum'])
    problems.push(`${path}: below the minimum ${String(s['minimum'])}`);
  if (isObj(value)) {
    if ('required' in s)
      for (const name of asStrings(s['required'], `${path}.required`))
        if (!(name in value)) problems.push(`${path}: missing required property ${name}`);
    if ('properties' in s) {
      const properties = asObj(s['properties'], `${path}.properties`);
      for (const [name, sub] of Object.entries(properties))
        if (name in value) problems.push(...validate(sub, value[name], `${path}.${name}`));
    }
  }
  if (Array.isArray(value) && 'items' in s)
    value.forEach((item, i) =>
      problems.push(...validate(s['items'], item, `${path}[${String(i)}]`)),
    );
  for (const keyword of ['oneOf', 'anyOf', 'allOf'] as const) {
    if (!(keyword in s)) continue;
    const alternatives: unknown[] = Array.isArray(s[keyword]) ? s[keyword] : [];
    const results = alternatives.map((a) => validate(a, value, path));
    const matching = results.filter((r) => r.length === 0).length;
    if (keyword === 'oneOf' && matching !== 1) {
      problems.push(
        `${path}: matches ${String(matching)} of the oneOf alternatives, not exactly one`,
      );
      // With no match, the alternative that came closest says what is wrong.
      const closest = results.reduce<string[] | undefined>(
        (best, r) => (best === undefined || r.length < best.length ? r : best),
        undefined,
      );
      if (matching === 0 && closest) problems.push(...closest);
    }
    if (keyword === 'anyOf' && matching === 0)
      problems.push(`${path}: matches none of the anyOf alternatives`);
    if (keyword === 'allOf' && matching !== alternatives.length)
      problems.push(`${path}: does not match every allOf alternative`);
  }
  return problems;
}

/** Validates against `$defs/<name>`. */
const check = (name: 'ClientFrame' | 'ServerFrame', value: unknown): string[] =>
  validate(deref(`#/$defs/${name}`), value);

describe('the validator (self-test)', () => {
  it('accepts a valid frame', () => {
    expect(check('ServerFrame', welcomeFrame())).toEqual([]);
    expect(check('ClientFrame', { t: 'ping' })).toEqual([]);
  });

  it('rejects a missing required field', () => {
    const rest = Object.fromEntries(
      Object.entries(welcomeFrame()).filter(([name]) => name !== 'feed_seq'),
    );
    const problems = check('ServerFrame', rest);
    expect(problems.length).toBeGreaterThan(0);
    expect(check('ClientFrame', { t: 'hello', client: 'web' }).join('\n')).toContain('subs');
  });

  it('rejects a wrong type, a negative offset and an unknown enum value', () => {
    expect(check('ServerFrame', { ...welcomeFrame(), feed_seq: '100' })).not.toEqual([]);
    expect(check('ServerFrame', { ...welcomeFrame(), feed_seq: -1 })).not.toEqual([]);
    expect(check('ServerFrame', { ...welcomeFrame(), feed_seq: 1.5 })).not.toEqual([]);
    expect(check('ServerFrame', { t: 'resync', reason: 'because' })).not.toEqual([]);
    expect(check('ServerFrame', { t: 'error', code: 'forbidden', sub: 5 })).not.toEqual([]);
  });

  it('rejects an unknown t and a system frame with an unknown kind', () => {
    expect(check('ServerFrame', { t: 'future' })).not.toEqual([]);
    expect(check('ClientFrame', { t: 'welcome' })).not.toEqual([]);
    expect(check('ServerFrame', { t: 'system', kind: 'other' })).not.toEqual([]);
    expect(check('ServerFrame', { t: 'system', kind: 'release' })).not.toEqual([]);
  });

  it('reads through $ref, arrays and nested objects', () => {
    const bad = changeFrame({
      ref: 'T-1',
      actor: { type: 'user', user_id: 5 as unknown as string },
    });
    expect(check('ServerFrame', bad).join('\n')).toContain('actor.user_id');
    expect(
      check('ServerFrame', changeFrame({ ref: 'T-1', subs: [1 as unknown as string] })),
    ).not.toEqual([]);
  });

  it('treats a keyword outside the supported subset as an error, not as valid', () => {
    expect(() => validate({ pattern: '^a$' }, 'a')).toThrow(/unsupported schema keyword pattern/);
    expect(() => validate({ type: 'date' }, 'a')).toThrow(/unsupported type/);
  });

  it('requires exactly one oneOf alternative', () => {
    const both = { oneOf: [{ type: 'string' }, { const: 'a' }] };
    expect(validate(both, 'a')).not.toEqual([]);
    expect(validate(both, 'b')).toEqual([]);
    expect(validate(both, 5)).not.toEqual([]);
  });
});

// ---- field manifests tied to protocol.ts by the type system -------------------------------

type Presence<F, K extends keyof F> =
  Pick<F, K> extends Required<Pick<F, K>> ? 'required' : 'optional';
type Kind<V> = unknown extends V
  ? 'any'
  : [NonNullable<V>] extends [string]
    ? 'string'
    : [NonNullable<V>] extends [number]
      ? 'number'
      : [NonNullable<V>] extends [boolean]
        ? 'boolean'
        : [NonNullable<V>] extends [readonly string[]]
          ? 'string[]'
          : [NonNullable<V>] extends [readonly unknown[]]
            ? 'array'
            : [NonNullable<V>] extends [object]
              ? 'object'
              : never;
/** Every property of `F` with whether it is required and its JSON kind. A wrong entry does not compile. */
type Spec<F> = { [K in keyof F]-?: readonly [Presence<F, K>, Kind<F[K]>] };
type Entry = readonly ['required' | 'optional', string];

/** Declares the manifest of the TypeScript type `F`; the parameter type makes it exact. */
const spec =
  <F>() =>
  (manifest: Spec<F>): Record<string, Entry> =>
    manifest;

// The generic is the standard trick for exact type equality.
/* eslint-disable @typescript-eslint/no-unnecessary-type-parameters */
type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
/* eslint-enable @typescript-eslint/no-unnecessary-type-parameters */
/** Compiles only when `T` is `true`. */
type Assert<T extends true> = T;

// Client to server.
const clientManifests = {
  hello: spec<HelloFrame>()({
    t: ['required', 'string'],
    client: ['required', 'string'],
    resume: ['optional', 'object'],
    subs: ['required', 'array'],
  }),
  sub: spec<SubFrame>()({
    t: ['required', 'string'],
    id: ['required', 'string'],
    topic: ['required', 'string'],
    from: ['optional', 'number'],
  }),
  unsub: spec<UnsubFrame>()({ t: ['required', 'string'], id: ['required', 'string'] }),
  presence: spec<ClientPresenceFrame>()({
    t: ['required', 'string'],
    location: ['required', 'string'],
    state: ['required', 'string'],
  }),
  ping: spec<PingFrame>()({ t: ['required', 'string'] }),
} satisfies Record<ClientFrame['t'], Record<string, Entry>>;
type _ClientTags = Assert<Equal<keyof typeof clientManifests, ClientFrame['t']>>;

// Server to client; `system` has a manifest per `kind`.
const serverManifests = {
  welcome: spec<WelcomeFrame>()({
    t: ['required', 'string'],
    session: ['required', 'string'],
    server_version: ['required', 'string'],
    min_client_version: ['required', 'string'],
    feed_seq: ['required', 'number'],
  }),
  change: spec<ChangeFrame>()({
    t: ['required', 'string'],
    subs: ['required', 'string[]'],
    ref: ['required', 'string'],
    event_type: ['required', 'string'],
    op: ['required', 'string'],
    version: ['optional', 'number'],
    fields: ['optional', 'string[]'],
    actor: ['optional', 'object'],
    at: ['optional', 'string'],
    feed_seq: ['required', 'number'],
    event_id: ['optional', 'string'],
    causation_id: ['optional', 'string'],
    client_key: ['optional', 'string'],
    data: ['optional', 'any'],
  }),
  notify: spec<NotifyFrame>()({
    t: ['required', 'string'],
    sub: ['required', 'string'],
    kind: ['required', 'string'],
    ref: ['optional', 'string'],
    id: ['optional', 'string'],
  }),
  chunk: spec<ChunkFrame>()({
    t: ['required', 'string'],
    sub: ['required', 'string'],
    offset: ['required', 'number'],
    data: ['required', 'any'],
  }),
  gap: spec<GapFrame>()({
    t: ['required', 'string'],
    sub: ['required', 'string'],
    from: ['required', 'number'],
    to: ['required', 'number'],
  }),
  presence: spec<ServerPresenceFrame>()({
    t: ['required', 'string'],
    location: ['required', 'string'],
    users: ['required', 'array'],
  }),
  resync: spec<ResyncFrame>()({
    t: ['required', 'string'],
    subs: ['optional', 'string[]'],
    reason: ['required', 'string'],
  }),
  system: {
    release: spec<ReleaseSystemFrame>()({
      t: ['required', 'string'],
      kind: ['required', 'string'],
      server_version: ['required', 'string'],
      min_client_version: ['required', 'string'],
    }),
    maintenance: spec<MaintenanceSystemFrame>()({
      t: ['required', 'string'],
      kind: ['required', 'string'],
      read_only: ['required', 'boolean'],
      message: ['optional', 'string'],
    }),
    move: spec<MoveSystemFrame>()({
      t: ['required', 'string'],
      kind: ['required', 'string'],
      state: ['required', 'string'],
      moved_to: ['optional', 'string'],
    }),
  },
  reconnect: spec<ReconnectFrame>()({
    t: ['required', 'string'],
    after_ms: ['required', 'number'],
  }),
  error: spec<ErrorFrame>()({
    t: ['required', 'string'],
    sub: ['optional', 'string'],
    code: ['required', 'string'],
    message: ['optional', 'string'],
  }),
  pong: spec<PongFrame>()({ t: ['required', 'string'] }),
} satisfies Record<ServerFrame['t'], Record<string, Entry> | Record<string, Record<string, Entry>>>;
type _ServerTags = Assert<Equal<keyof typeof serverManifests, ServerFrame['t']>>;
type _SystemKinds = Assert<
  Equal<keyof (typeof serverManifests)['system'], Extract<ServerFrame, { t: 'system' }>['kind']>
>;

// Objects inside frames: the schema's parts and the TypeScript types they correspond to.
const parts = {
  WireActor: {
    direction: 'server',
    manifest: spec<Actor>()({
      type: ['required', 'string'],
      user_id: ['optional', 'string'],
      agent: ['optional', 'object'],
    }),
  },
  WireAgent: {
    direction: 'server',
    manifest: spec<NonNullable<Actor['agent']>>()({
      kind: ['required', 'string'],
      ref: ['optional', 'string'],
    }),
  },
  PresenceEntry: {
    direction: 'server',
    manifest: spec<PresenceEntry>()({
      user_id: ['required', 'string'],
      state: ['required', 'string'],
    }),
  },
  SubSpec: {
    direction: 'client',
    manifest: spec<SubSpec>()({
      id: ['required', 'string'],
      topic: ['required', 'string'],
      from: ['optional', 'number'],
    }),
  },
  Resume: {
    direction: 'client',
    manifest: spec<NonNullable<HelloFrame['resume']>>()({ feed_seq: ['required', 'number'] }),
  },
} as const;

/** The ops `protocol.ts` knows; the compile-time check ties the list to the `ChangeOp` type. */
const TS_OPS = [
  'created',
  'updated',
  'archived',
  'restored',
  'deleted',
  'merged',
] as const satisfies readonly ChangeOp[];
type _Ops = Assert<Equal<(typeof TS_OPS)[number], ChangeOp>>;

/** Keeps the compile-time assertions "used" for the linter. */
export type DriftAssertions = [_ClientTags, _ServerTags, _SystemKinds, _Ops];

// ---- reading the schema -------------------------------------------------------------------

interface Flat {
  properties: Obj;
  required: string[];
}

/** The variants of a schema node: `$ref`s resolved and merged, `oneOf` expanded. */
function flatten(node: unknown): Flat[] {
  const s = asObj(node, 'schema node');
  let variants: Flat[] = [
    {
      properties: isObj(s['properties']) ? { ...s['properties'] } : {},
      required: 'required' in s ? asStrings(s['required'], 'required') : [],
    },
  ];
  const cross = (others: Flat[]): Flat[] =>
    variants.flatMap((a) =>
      others.map((b) => ({
        properties: { ...a.properties, ...b.properties },
        required: [...new Set([...a.required, ...b.required])],
      })),
    );
  if ('$ref' in s) variants = cross(flatten(deref(s['$ref'])));
  if ('oneOf' in s) {
    const alternatives = s['oneOf'];
    if (!Array.isArray(alternatives)) throw new Error('oneOf is not an array');
    variants = cross(alternatives.flatMap(flatten));
  }
  return variants;
}

/** The JSON kind of a property schema, in the manifests' vocabulary. */
function kindOf(node: unknown): string {
  if (node === true) return 'any';
  const s = asObj(node, 'property schema');
  if ('$ref' in s) return kindOf(deref(s['$ref']));
  if ('type' in s) {
    const types: unknown[] = Array.isArray(s['type']) ? s['type'] : [s['type']];
    const type = types.find((t) => t !== 'null');
    if (type === 'integer' || type === 'number') return 'number';
    if (type === 'array') {
      const items = s['items'];
      return items !== undefined && kindOf(items) === 'string' ? 'string[]' : 'array';
    }
    if (typeof type === 'string') return type;
  }
  if ('oneOf' in s && Array.isArray(s['oneOf'])) {
    const kinds = new Set(s['oneOf'].map(kindOf));
    return kinds.size === 1 ? ([...kinds][0] ?? 'any') : 'any';
  }
  if ('const' in s) return typeof s['const'];
  return 'any';
}

function branchOf(frame: 'ClientFrame' | 'ServerFrame', t: string): unknown {
  const alternatives = asObj(deref(`#/$defs/${frame}`), frame)['oneOf'];
  if (!Array.isArray(alternatives)) throw new Error(`${frame} has no oneOf`);
  const found = alternatives.filter(
    (a) => asObj(asObj(asObj(a, 'branch')['properties'], 'properties')['t'], 't')['const'] === t,
  );
  if (found.length !== 1) throw new Error(`${frame} has ${String(found.length)} branches for ${t}`);
  return found[0];
}

/**
 * Compares a manifest with one schema variant under the direction's relation rules; returns
 * the problems.
 */
function compare(
  label: string,
  direction: 'server' | 'client',
  manifest: Record<string, Entry>,
  variant: Flat,
): string[] {
  const problems: string[] = [];
  const ts = Object.keys(manifest).sort();
  const rust = Object.keys(variant.properties).sort();
  if (JSON.stringify(ts) !== JSON.stringify(rust))
    problems.push(
      `${label}: properties differ: TypeScript [${ts.join(', ')}], schema [${rust.join(', ')}]`,
    );
  for (const [name, [presence, kind]] of Object.entries(manifest)) {
    if (!(name in variant.properties)) continue;
    const schemaKind = kindOf(variant.properties[name]);
    if (schemaKind !== kind)
      problems.push(`${label}.${name}: TypeScript ${kind}, schema ${schemaKind}`);
    const schemaRequired = variant.required.includes(name);
    if (direction === 'server' && presence === 'required' && !schemaRequired)
      problems.push(`${label}.${name}: required in TypeScript but the server may omit it`);
    if (direction === 'client' && schemaRequired && presence !== 'required')
      problems.push(`${label}.${name}: required by the server but optional in TypeScript`);
  }
  return problems;
}

function singleVariant(node: unknown, label: string): Flat {
  const variants = flatten(node);
  if (variants.length !== 1) throw new Error(`${label} has ${String(variants.length)} variants`);
  const [variant] = variants;
  if (!variant) throw new Error(`${label} has no variant`);
  return variant;
}

describe('field manifests against the Rust export', () => {
  it.each(Object.keys(clientManifests))('client frame %s', (t) => {
    const manifest = clientManifests[t as keyof typeof clientManifests];
    const variant = singleVariant(branchOf('ClientFrame', t), `client ${t}`);
    expect(compare(`client ${t}`, 'client', manifest, variant)).toEqual([]);
  });

  it.each(Object.keys(serverManifests).filter((t) => t !== 'system'))('server frame %s', (t) => {
    const manifest = serverManifests[t as Exclude<keyof typeof serverManifests, 'system'>];
    const variant = singleVariant(branchOf('ServerFrame', t), `server ${t}`);
    expect(compare(`server ${t}`, 'server', manifest, variant)).toEqual([]);
  });

  it.each(Object.keys(serverManifests.system))('server frame system.%s', (kind) => {
    const manifest = serverManifests.system[kind as keyof typeof serverManifests.system];
    const variants = flatten(branchOf('ServerFrame', 'system')).filter(
      (v) => asObj(v.properties['kind'], 'kind')['const'] === kind,
    );
    expect(variants).toHaveLength(1);
    const [variant] = variants;
    if (!variant) throw new Error('no variant');
    expect(compare(`server system.${kind}`, 'server', manifest, variant)).toEqual([]);
  });

  it('has a system variant for every kind and nothing else', () => {
    const kinds = flatten(branchOf('ServerFrame', 'system')).map(
      (v) => asObj(v.properties['kind'], 'kind')['const'],
    );
    expect(kinds.sort()).toEqual(Object.keys(serverManifests.system).sort());
  });

  it.each(Object.entries(parts))('part %s', (name, part) => {
    const variant = singleVariant(deref(`#/$defs/${name}`), name);
    expect(compare(name, part.direction, part.manifest, variant)).toEqual([]);
  });

  it('has exactly the frames and parts of the manifests', () => {
    const tags = (frame: 'ClientFrame' | 'ServerFrame'): string[] => {
      const alternatives = asObj(deref(`#/$defs/${frame}`), frame)['oneOf'];
      if (!Array.isArray(alternatives)) throw new Error('no oneOf');
      return alternatives
        .map((a) => asObj(asObj(asObj(a, 'branch')['properties'], 'p')['t'], 't')['const'])
        .map(String)
        .sort();
    };
    expect(tags('ClientFrame')).toEqual(Object.keys(clientManifests).sort());
    expect(tags('ServerFrame')).toEqual(Object.keys(serverManifests).sort());
    // The remaining definitions are the parts, the shared enums and the system body.
    const covered = new Set([
      'ClientFrame',
      'ServerFrame',
      'ChangeFrame',
      'SystemBody',
      'ChangeOp',
      'ErrorCode',
      'ResyncReason',
      ...Object.keys(parts),
    ]);
    expect(Object.keys(defs).filter((name) => !covered.has(name))).toEqual([]);
  });

  it('the property of every frame is tagged by its t', () => {
    for (const t of Object.keys(serverManifests)) {
      const branch = asObj(branchOf('ServerFrame', t), t);
      expect(asObj(asObj(branch['properties'], 'properties')['t'], 't')['type']).toBe('string');
    }
  });
});

// ---- constants and tables ------------------------------------------------------------------

describe('constants and tables', () => {
  const closeCodes = asObj(root['x-close-codes'], 'x-close-codes');

  it('the close codes of protocol.ts are the schema ones', () => {
    expect(closeCodes['auth_ended']).toBe(CLOSE_AUTH_ENDED);
    expect(closeCodes['slow_consumer']).toBe(CLOSE_SLOW_CONSUMER);
    expect(closeCodes['restart']).toBe(CLOSE_RESTART);
  });

  it('lists every ADR-0005 close code once', () => {
    expect(Object.values(closeCodes).sort()).toEqual([1001, 1003, 1008, 1012, 1013, 4008, 4401]);
  });

  it('MAX_SUBSCRIPTIONS is the schema limit', () => {
    expect(asObj(root['x-limits'], 'x-limits')['max_subscriptions']).toBe(MAX_SUBSCRIPTIONS);
  });

  it('the ops of protocol.ts are the ChangeOp values of the schema', () => {
    const consts = asObj(defs['ChangeOp'], 'ChangeOp')['oneOf'];
    if (!Array.isArray(consts)) throw new Error('ChangeOp has no oneOf');
    expect(consts.map((c) => asObj(c, 'op')['const'])).toEqual([...TS_OPS]);
  });

  it('knows the error code and resync reason the client reacts to', () => {
    expect(asStrings(root['x-error-codes'], 'x-error-codes')).toContain('forbidden');
    expect(asStrings(root['x-resync-reasons'], 'x-resync-reasons')).toContain('acl_changed');
  });

  it('the enum definitions list what the tables list', () => {
    const consts = (name: string): unknown[] => {
      const alternatives = asObj(defs[name], name)['oneOf'];
      if (!Array.isArray(alternatives)) throw new Error(`${name} has no oneOf`);
      return alternatives.map((a) => asObj(a, name)['const']);
    };
    expect(consts('ErrorCode')).toEqual(asStrings(root['x-error-codes'], 'x-error-codes'));
    expect(consts('ResyncReason')).toEqual(asStrings(root['x-resync-reasons'], 'x-resync-reasons'));
  });
});

// ---- builders, examples and real client output validate -------------------------------------

function expectValid(frame: 'ClientFrame' | 'ServerFrame', value: unknown): void {
  expect(check(frame, value), JSON.stringify(value)).toEqual([]);
}

describe('every builder of testing/frames.ts validates against the schema', () => {
  const builders: [string, ServerFrame][] = [
    ['welcomeFrame', welcomeFrame()],
    ['changeFrame', changeFrame({ ref: 'T-1' })],
    [
      'changeFrame with every optional field',
      changeFrame({
        ref: 'T-1',
        fields: ['status'],
        causation_id: 'ev-0',
        client_key: 'key-1',
        data: { title: 'x' },
        actor: { type: 'agent', user_id: 'user-1', agent: { kind: 'thread', ref: 'TH-1' } },
      }),
    ],
    ['linkChangeFrame', linkChangeFrame({ ref: 'L-1' })],
    ['notifyFrame', notifyFrame()],
    ['notifyFrame with ref and id', notifyFrame({ ref: 'T-1', id: 'inbox-1' })],
    ['chunkFrame', chunkFrame()],
    ['gapFrame', gapFrame()],
    ['presenceFrame', presenceFrame()],
    ['presenceFrame with users', presenceFrame({ users: [{ user_id: 'u1', state: 'editing' }] })],
    ['resyncFrame', resyncFrame()],
    ['resyncFrame with subs', resyncFrame({ subs: ['s1'], reason: 'graph_changed' })],
    ['releaseFrame', releaseFrame()],
    ['maintenanceFrame', maintenanceFrame()],
    ['maintenanceFrame with a message', maintenanceFrame({ message: 'Upgrade' })],
    ['moveFrame', moveFrame()],
    ['moveFrame with moved_to', moveFrame({ state: 'moved', moved_to: 'https://wrapt.example' })],
    ['reconnectFrame', reconnectFrame(2300)],
    ['errorFrame', errorFrame()],
    [
      'errorFrame with sub and message',
      errorFrame({ sub: 's1', code: 'invalid_topic', message: 'x' }),
    ],
    ['pongFrame', pongFrame()],
  ];

  it.each(builders)('%s', (_name, frame) => {
    expectValid('ServerFrame', frame);
  });

  it('every t of the schema has a builder here', () => {
    const covered = new Set(builders.map(([, f]) => f.t));
    expect([...covered].sort()).toEqual(Object.keys(serverManifests).sort());
  });
});

describe('the ADR-0005 examples validate against the schema', () => {
  // Verbatim from the protocol section of ADR-0005 (and `protocol.test.ts`).
  const clientExamples = [
    `{"t":"hello","client":"web/2026.10.20+abc123","resume":{"feed_seq":184200},
 "subs":[{"id":"s1","topic":"entity:T-205"},{"id":"s2","topic":"collection:tasks"}]}`,
    `{"t":"sub","id":"s1","topic":"entity:T-205"}`,
    `{"t":"sub","id":"s2","topic":"collection:tasks"}`,
    `{"t":"sub","id":"s3","topic":"links:M-41"}`,
    `{"t":"sub","id":"s4","topic":"channel:thread:TH-1/output","from":5120}`,
    `{"t":"unsub","id":"s1"}`,
    `{"t":"presence","location":"T-205","state":"editing"}`,
    `{"t":"ping"}`,
  ];
  const serverExamples = [
    `{"t":"welcome","session":"…","server_version":"2026.10.20+def456","min_client_version":"2026.10.14","feed_seq":184223}`,
    `{"t":"change","subs":["s1","s2"],"ref":"T-205","event_type":"tasks.task.updated","op":"updated",
 "version":13,"fields":["status"],"actor":{"type":"agent","user_id":"…","agent":{"kind":"thread","ref":"TH-1"}},
 "at":"2026-10-20T13:06:11.402Z","feed_seq":184224,"event_id":"…","causation_id":"…","client_key":"01JB…"}`,
    `{"t":"notify","sub":"s6","kind":"inbox.item.created","ref":"T-205","id":"…"}`,
    `{"t":"chunk","sub":"s4","offset":5121,"data":{"kind":"message","role":"assistant","text":"Looking at the diff…"}}`,
    `{"t":"gap","sub":"s4","from":5121,"to":5300}`,
    `{"t":"presence","location":"T-205","users":[{"user_id":"…","state":"editing"}]}`,
    `{"t":"resync","subs":["s2"],"reason":"acl_changed"}`,
    `{"t":"system","kind":"release","server_version":"2026.10.21+0a1b2c","min_client_version":"2026.10.21"}`,
    `{"t":"reconnect","after_ms":2300}`,
    `{"t":"error","sub":"s5","code":"forbidden"}`,
    `{"t":"pong"}`,
  ];

  it.each(clientExamples)('client: %s', (text) => {
    expectValid('ClientFrame', JSON.parse(text));
  });

  it.each(serverExamples)('server: %s', (text) => {
    expectValid('ServerFrame', JSON.parse(text));
  });

  it('covers every frame type of the schema', () => {
    const tagsOf = (examples: string[]): string[] =>
      [...new Set(examples.map((e) => asObj(JSON.parse(e), 'example')['t'] as string))].sort();
    expect(tagsOf(clientExamples)).toEqual(Object.keys(clientManifests).sort());
    expect(tagsOf(serverExamples)).toEqual(Object.keys(serverManifests).sort());
  });
});

describe('frames the real client sends validate against the schema', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('hello, sub, unsub, presence and ping', async () => {
    const server = createMockRealtimeServer();
    const client = new RealtimeClient({
      url: 'ws://localhost/api/v1/ws',
      client: 'web/2026.10.23',
      WebSocket: server.WebSocket,
      resumeFeedSeq: 500,
      random: () => 0.5,
      onlineTarget: new EventTarget(),
      visibilityTarget: new EventTarget(),
      isVisible: () => true,
    });
    client.subscribe('entity:T-1');
    client.hold('user:me');
    client.subscribe('channel:thread:TH-1/output', { from: 40 });
    client.connect();
    await vi.advanceTimersByTimeAsync(0);
    const release = client.subscribe('collection:tasks');
    client.sendPresence('T-1', 'editing');
    await vi.advanceTimersByTimeAsync(0);
    release();
    await vi.advanceTimersByTimeAsync(60_000);
    const sent = server.allFrames().map((f) => f.frame);
    expect(new Set(sent.map((f) => f.t))).toEqual(new Set(Object.keys(clientManifests)));
    for (const frame of sent) expectValid('ClientFrame', frame);
    client.stop();
  });
});
