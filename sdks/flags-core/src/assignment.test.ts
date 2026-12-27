import { createHash } from 'node:crypto';
import { assignmentId, loadAssignmentVectors } from '@wrapt/analytics-conformance';
import { describe, expect, it } from 'vitest';
import { FlagsEngine, UNIT_ATTRIBUTES, type UnitType } from './engine.ts';

const UNIT_OF = { visitor_id: 'visitor', user_id: 'user', account_id: 'account' } as const;
const IDS = { visitor_id: 'visitorId', user_id: 'userId', account_id: 'accountId' } as const;
const KEYS = ['A', 'B', 'C', 'D'];

const vectors = loadAssignmentVectors();

describe('assignment vectors through FlagsEngine (100,000 ids per case)', () => {
  it.each(vectors.cases.map((c) => [c.name, c] as const))('%s', (_name, c) => {
    const unit: UnitType = UNIT_OF[c.hash_attribute];
    expect(UNIT_ATTRIBUTES[unit]).toBe(c.hash_attribute);
    const e = c.experiment;
    const engine = new FlagsEngine({
      sdk: 'flags-core-test',
      sdkVersion: '0.0.0',
      onExposure: () => undefined,
    });
    const n = e.weights.length;
    const ok = engine.setPayload({
      format: 1,
      payload_version: '1',
      features: {
        flag: {
          defaultValue: false,
          rules: [
            {
              key: e.key,
              seed: e.seed,
              hashVersion: e.hashVersion,
              hashAttribute: c.hash_attribute,
              variations: KEYS.slice(0, n).map((_k, i) => i),
              weights: e.weights,
              coverage: e.coverage,
              ...(e.namespace ? { namespace: e.namespace } : {}),
              meta: KEYS.slice(0, n).map((key) => ({ key })),
            },
          ],
        },
      },
      experiments: {
        [e.key]: { id: '018f2b6c-1111-7000-8000-000000000001', unit_type: unit, phase: 1 },
      },
    });
    expect(ok).toEqual({ ok: true });

    const counts = new Array<number>(n + 1).fill(0);
    const chars: string[] = [];
    for (let i = 0; i < vectors.count; i++) {
      const scope = engine.scope({
        ids: { [IDS[c.hash_attribute]]: assignmentId(c, i) },
        tracking: false,
        source: 'server',
      });
      const v = scope.getVariant(e.key);
      const idx = v === undefined ? -1 : KEYS.indexOf(v);
      const slot = idx < 0 ? n : idx;
      counts[slot] = (counts[slot] ?? 0) + 1;
      chars.push(idx < 0 ? '-' : String(idx));
    }
    const result = chars.join('');
    expect(counts).toEqual(c.counts);
    expect(result.slice(0, 1000)).toBe(c.sample);
    expect(createHash('sha256').update(result).digest('hex')).toBe(c.sha256);
  });
});
