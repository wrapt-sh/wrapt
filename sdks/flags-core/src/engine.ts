/**
 * The flags engine: payload format v1 (plan D3), units (D4), exposures (D7), hand-off (D8),
 * forcing (D10). Evaluation is GrowthBook's vendored core; this file maps it to Wrapt.
 */

import { DedupeSet } from './dedupe.ts';
import {
  evalFeature,
  getStickyBucketAttributes,
  makeContext,
  type Experiment,
  type StickyAssignmentsDocument,
  type FeatureDefinition,
  type Result,
} from './gb.ts';

export type Source = 'browser' | 'server' | 'edge';
export type UnitType = 'visitor' | 'user' | 'account';
export const UNIT_ATTRIBUTES: Record<UnitType, 'visitor_id' | 'user_id' | 'account_id'> = {
  visitor: 'visitor_id',
  user: 'user_id',
  account: 'account_id',
};

export interface Exposure {
  experiment_key: string;
  experiment_id: string;
  phase: number;
  variation_key: string;
  variation_index: number;
  unit_type: UnitType;
  unit_id: string;
  flag_key: string;
  hash_version: number;
  sdk: string;
  sdk_version: string;
  source: Source;
  handoff_mismatch?: true;
}

export interface ScopeInput {
  attributes?: Record<string, unknown>;
  ids?: { visitorId?: string; userId?: string; accountId?: string };
  /** Experiment key to variation key. */
  forced?: Record<string, string>;
  tracking: boolean;
  source: Source;
  hint?: { assigned: Record<string, string>; source: Source };
  sticky?: boolean;
}

export interface EngineOptions {
  sdk: string;
  sdkVersion: string;
  now?: () => number;
  dedupe?: { max?: number; ttlMs?: number };
  /** Web only: a GrowthBook synchronous sticky bucket service. */
  stickyBucketService?: unknown;
  onExposure(exposure: Exposure, scope: ScopeInput): void;
}

export interface Scope {
  isOn(flagKey: string): boolean;
  getValue<T>(flagKey: string, fallback: T): T;
  getVariant(experimentKey: string): string | undefined;
  track(experimentKey: string): void;
  assigned(): Record<string, string>;
}

export interface FlagsStats {
  exposures: number;
  deduped: number;
  missingHashAttribute: number;
  invalidUnitId: number;
  invalidRules: number;
  payloadErrors: number;
  handoffMismatch: number;
}

export interface ExperimentEntry {
  id: string;
  unit_type: UnitType;
  phase: number;
}

export interface Payload {
  format: 1;
  client_key?: string;
  kind?: string;
  payload_version?: string;
  features: Record<string, FeatureDefinition>;
  experiments: Record<string, ExperimentEntry>;
}

type Rule = Record<string, unknown>;
interface Registered {
  flagKey: string;
  rule: Rule;
  entry: ExperimentEntry;
  keys: string[];
}

const UNIT_TYPES = new Set<string>(['visitor', 'user', 'account']);
const PRINTABLE_ASCII = /^[\x20-\x7e]+$/;

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

/** "AB-14:B,AB-15:A" (already URL-decoded); malformed parts are ignored. */
export function parseForce(value: string | null | undefined): Record<string, string> {
  const out: Record<string, string> = {};
  if (!value) return out;
  for (const part of value.split(',')) {
    const i = part.indexOf(':');
    if (i < 0) continue;
    const k = part.slice(0, i).trim();
    const v = part.slice(i + 1).trim();
    if (k !== '' && v !== '') out[k] = v;
  }
  return out;
}

export function formatForce(map: Record<string, string>): string {
  return Object.entries(map)
    .map(([k, v]) => `${k}:${v}`)
    .join(',');
}

function validEntry(e: unknown): e is ExperimentEntry {
  return (
    isObj(e) &&
    typeof e.id === 'string' &&
    typeof e.unit_type === 'string' &&
    UNIT_TYPES.has(e.unit_type) &&
    Number.isInteger(e.phase) &&
    (e.phase as number) >= 0
  );
}

function metaKeys(rule: Rule): string[] | undefined {
  const variations = rule.variations;
  const meta = rule.meta;
  if (!Array.isArray(variations) || !Array.isArray(meta) || meta.length !== variations.length)
    return undefined;
  const keys: string[] = [];
  for (const m of meta) {
    if (!isObj(m) || typeof m.key !== 'string' || m.key === '') return undefined;
    keys.push(m.key);
  }
  return keys;
}

export class FlagsEngine {
  private current: Payload | undefined;
  private features: Record<string, FeatureDefinition> = {};
  private experiments = new Map<string, Registered>();
  private flagExperiments = new Map<string, Registered[]>();
  private readonly counters: FlagsStats = {
    exposures: 0,
    deduped: 0,
    missingHashAttribute: 0,
    invalidUnitId: 0,
    invalidRules: 0,
    payloadErrors: 0,
    handoffMismatch: 0,
  };
  private readonly dedupe: DedupeSet;
  private readonly now: () => number;

  constructor(private readonly opts: EngineOptions) {
    this.now = opts.now ?? Date.now;
    this.dedupe = new DedupeSet(
      opts.dedupe?.max ?? 100_000,
      opts.dedupe?.ttlMs ?? 86_400_000,
      this.now,
    );
  }

  setPayload(raw: unknown): { ok: true } | { ok: false; error: string } {
    const fail = (error: string) => {
      this.counters.payloadErrors++;
      return { ok: false as const, error };
    };
    if (!isObj(raw)) return fail('payload must be an object');
    if (raw.format !== 1) return fail(`unsupported payload format ${JSON.stringify(raw.format)}`);
    if (!isObj(raw.features)) return fail('payload.features must be an object');
    if (raw.experiments !== undefined && !isObj(raw.experiments))
      return fail('payload.experiments must be an object');
    const entries = raw.experiments ?? {};

    const features: Record<string, FeatureDefinition> = {};
    const experiments = new Map<string, Registered>();
    const byFlag = new Map<string, Registered[]>();
    let invalid = 0;
    for (const [flagKey, def] of Object.entries(raw.features)) {
      if (!isObj(def)) {
        invalid++;
        continue;
      }
      const rules: Rule[] = [];
      const reg: Registered[] = [];
      for (const r of Array.isArray(def.rules) ? (def.rules as unknown[]) : []) {
        if (!isObj(r)) {
          invalid++;
          continue;
        }
        if (!Array.isArray(r.variations)) {
          rules.push(r); // force or rollout rule
          continue;
        }
        const entry = typeof r.key === 'string' ? entries[r.key] : undefined;
        const keys = metaKeys(r);
        if (
          typeof r.key !== 'string' ||
          !validEntry(entry) ||
          !keys ||
          r.hashVersion !== 2 ||
          r.hashAttribute !== UNIT_ATTRIBUTES[entry.unit_type]
        ) {
          invalid++;
          continue;
        }
        rules.push(r);
        const registered = { flagKey, rule: r, entry, keys };
        reg.push(registered);
        if (!experiments.has(r.key)) experiments.set(r.key, registered);
      }
      features[flagKey] = { ...def, rules } as FeatureDefinition;
      byFlag.set(flagKey, reg);
    }
    this.counters.invalidRules += invalid;
    const validEntries: Record<string, ExperimentEntry> = {};
    for (const [k, e] of Object.entries(entries)) if (validEntry(e)) validEntries[k] = e;
    this.current = {
      format: 1,
      ...(typeof raw.client_key === 'string' ? { client_key: raw.client_key } : {}),
      ...(typeof raw.kind === 'string' ? { kind: raw.kind } : {}),
      ...(typeof raw.payload_version === 'string' ? { payload_version: raw.payload_version } : {}),
      features,
      experiments: validEntries,
    };
    this.features = features;
    this.experiments = experiments;
    this.flagExperiments = byFlag;
    return { ok: true };
  }

  hasPayload(): boolean {
    return this.current !== undefined;
  }
  payloadVersion(): string | undefined {
    return this.current?.payload_version;
  }
  payload(): Payload | undefined {
    return this.current;
  }
  stats(): FlagsStats {
    return { ...this.counters };
  }

  scope(input: ScopeInput): Scope {
    return new EngineScope(this, input);
  }

  /** @internal used by EngineScope */
  _internals() {
    return {
      counters: this.counters,
      features: this.features,
      experiments: this.experiments,
      flagExperiments: this.flagExperiments,
      dedupe: this.dedupe,
      opts: this.opts,
    };
  }
}

interface Tracked {
  experiment: Experiment<unknown>;
  result: Result<unknown>;
}

class EngineScope implements Scope {
  private readonly attrs: Record<string, unknown>;
  private readonly assignedMap: Record<string, string> = {};
  private readonly mismatched = new Set<string>();
  private readonly int: ReturnType<FlagsEngine['_internals']>;

  constructor(
    engine: FlagsEngine,
    private readonly input: ScopeInput,
  ) {
    this.int = engine._internals();
    const attrs: Record<string, unknown> = {};
    const ids = input.ids ?? {};
    if (ids.visitorId !== undefined) attrs.visitor_id = ids.visitorId;
    if (ids.userId !== undefined) attrs.user_id = ids.userId;
    if (ids.accountId !== undefined) attrs.account_id = ids.accountId;
    for (const [k, v] of Object.entries(input.attributes ?? {})) attrs[k] = v;
    for (const name of Object.values(UNIT_ATTRIBUTES)) {
      const v = attrs[name];
      if (v === undefined) continue;
      const drop = (): void => {
        attrs[name] = undefined;
      };
      const s = typeof v === 'number' ? String(v) : v;
      if (typeof s !== 'string' || s === '') {
        drop();
      } else if (!PRINTABLE_ASCII.test(s)) {
        drop();
        this.int.counters.invalidUnitId++;
      } else {
        attrs[name] = s;
      }
    }
    this.attrs = attrs;
  }

  isOn(flagKey: string): boolean {
    return this.evaluate(flagKey).on;
  }

  getValue<T>(flagKey: string, fallback: T): T {
    const { value } = this.evaluate(flagKey);
    return value === null || value === undefined ? fallback : (value as T);
  }

  getVariant(experimentKey: string): string | undefined {
    const reg = this.int.experiments.get(experimentKey);
    if (!reg) return undefined;
    return this.evaluate(reg.flagKey, experimentKey).variant;
  }

  track(experimentKey: string): void {
    this.getVariant(experimentKey);
  }

  assigned(): Record<string, string> {
    return { ...this.assignedMap };
  }

  private evaluate(
    flagKey: string,
    only?: string,
  ): { on: boolean; value: unknown; variant: string | undefined } {
    const none = { on: false, value: undefined, variant: undefined };
    if (!this.int.features[flagKey]) return none;

    const regs = this.int.flagExperiments.get(flagKey) ?? [];
    if (regs.some((r) => this.attrs[r.rule.hashAttribute as string] === undefined)) {
      this.int.counters.missingHashAttribute++;
    }

    const forcedVariations: Record<string, number> = {};
    for (const [expKey, variationKey] of Object.entries(this.input.forced ?? {})) {
      const idx = this.int.experiments.get(expKey)?.keys.indexOf(variationKey) ?? -1;
      if (idx >= 0) forcedVariations[expKey] = idx;
    }

    const calls: Tracked[] = [];
    const sticky = this.input.sticky ? stickyFor(this.int.opts.stickyBucketService) : undefined;
    const base = {
      features: this.int.features,
      attributes: this.attrs as never,
      forcedVariations,
      trackingCallback: (experiment: Experiment<unknown>, result: Result<unknown>) => {
        calls.push({ experiment, result });
      },
    };
    let ctx = makeContext(base);
    if (sticky) {
      const docs = sticky.getAllAssignmentsSync(getStickyBucketAttributes(ctx));
      ctx = makeContext({
        ...base,
        stickyBucketAssignmentDocs: docs,
        saveStickyBucketAssignmentDoc: (doc) => sticky.saveAssignments(doc),
      });
    }
    const res = evalFeature(flagKey, ctx);

    for (const { experiment, result } of calls) {
      const expKey = experiment.key;
      if (only !== undefined && expKey !== only) continue;
      this.onTracked(flagKey, expKey, result);
    }

    let variant: string | undefined;
    const er = res.experimentResult;
    if (res.experiment && er && er.inExperiment) {
      const reg = this.int.experiments.get(res.experiment.key);
      if (reg && (only === undefined || only === res.experiment.key)) {
        variant = reg.keys[er.variationId];
      }
    }
    return { on: res.on, value: res.value, variant };
  }

  private onTracked(flagKey: string, expKey: string, result: Result<unknown>): void {
    const reg = this.int.experiments.get(expKey);
    if (!reg) return;
    const evaluated = reg.keys[result.variationId];
    const unitId = result.hashValue;
    if (evaluated === undefined || typeof unitId !== 'string') return;
    this.assignedMap[expKey] = evaluated;
    if (!this.input.tracking) return;

    let variationKey = evaluated;
    let source = this.input.source;
    let mismatch = false;
    const hint = this.input.hint;
    const hinted = hint?.assigned[expKey];
    if (hint && hinted !== undefined && reg.keys.includes(hinted)) {
      source = hint.source;
      if (hinted !== evaluated) {
        variationKey = hinted;
        mismatch = true;
        if (!this.mismatched.has(expKey)) {
          this.mismatched.add(expKey);
          this.int.counters.handoffMismatch++;
        }
      }
    }

    const dedupeKey = [expKey, reg.entry.phase, unitId, variationKey].join('\u0000');
    if (this.int.dedupe.check(dedupeKey)) {
      this.int.counters.deduped++;
      return;
    }
    const exposure: Exposure = {
      experiment_key: expKey,
      experiment_id: reg.entry.id,
      phase: reg.entry.phase,
      variation_key: variationKey,
      variation_index: reg.keys.indexOf(variationKey),
      unit_type: reg.entry.unit_type,
      unit_id: unitId,
      flag_key: flagKey,
      hash_version: 2,
      sdk: this.int.opts.sdk,
      sdk_version: this.int.opts.sdkVersion,
      source,
      ...(mismatch ? { handoff_mismatch: true as const } : {}),
    };
    this.int.counters.exposures++;
    this.int.opts.onExposure(exposure, this.input);
  }
}

interface SyncSticky {
  getAllAssignmentsSync(attrs: Record<string, string>): never;
  saveAssignments(doc: StickyAssignmentsDocument): Promise<unknown>;
}

function stickyFor(service: unknown): SyncSticky | undefined {
  if (
    isObj(service) &&
    typeof service.getAllAssignmentsSync === 'function' &&
    typeof service.saveAssignments === 'function'
  ) {
    return service as unknown as SyncSticky;
  }
  return undefined;
}
