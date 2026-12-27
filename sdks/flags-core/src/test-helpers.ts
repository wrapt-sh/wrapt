import { FlagsEngine, type EngineOptions, type Exposure, type ScopeInput } from './engine.ts';

export const EXP_ID = '018f2b6c-1111-7000-8000-000000000001';

export function rule(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    key: 'AB-1',
    seed: '0123456789abcdef',
    hashVersion: 2,
    hashAttribute: 'visitor_id',
    variations: [false, true],
    weights: [0.5, 0.5],
    coverage: 1,
    meta: [{ key: 'A' }, { key: 'B' }],
    ...over,
  };
}

export function payload(
  over: {
    rules?: Record<string, unknown>[];
    experiments?: Record<string, unknown>;
    features?: Record<string, unknown>;
  } = {},
): Record<string, unknown> {
  return {
    format: 1,
    client_key: 'sdk-web-example',
    kind: 'browser',
    payload_version: '17',
    features: over.features ?? {
      'new-checkout': { defaultValue: false, rules: over.rules ?? [rule()] },
    },
    experiments: over.experiments ?? {
      'AB-1': { id: EXP_ID, unit_type: 'visitor', phase: 2 },
    },
  };
}

export interface Wrapt {
  engine: FlagsEngine;
  exposures: { exposure: Exposure; scope: ScopeInput }[];
  clock: { now: number };
}

export function wrapt(p?: unknown, opts: Partial<EngineOptions> = {}): Wrapt {
  const exposures: Wrapt['exposures'] = [];
  const clock = { now: 1_000_000 };
  const engine = new FlagsEngine({
    sdk: 'flags-core-test',
    sdkVersion: '0.0.0',
    now: () => clock.now,
    onExposure: (exposure, scope) => exposures.push({ exposure, scope }),
    ...opts,
  });
  if (p !== undefined) {
    const r = engine.setPayload(p);
    if (!r.ok) throw new Error(r.error);
  }
  return { engine, exposures, clock };
}

export function visitorIn(h: FlagsEngine, variant: 'A' | 'B', experiment = 'AB-1'): string {
  for (let i = 0; i < 1000; i++) {
    const id = `018f2b6c-0000-7000-8000-${String(i).padStart(12, '0')}`;
    if (
      h
        .scope({ ids: { visitorId: id }, tracking: false, source: 'server' })
        .getVariant(experiment) === variant
    )
      return id;
  }
  throw new Error('no visitor found');
}
