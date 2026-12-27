import { describe, expect, it } from 'vitest';
import { changeSummary, parseValue, ruleText, sortFlags, valueText } from './flags-model';
import type { FlagChange } from './types';

const change = (c: Partial<FlagChange>): FlagChange => ({
  at: '2026-10-12T09:00:00Z',
  changed_by: 'u',
  id: 'c',
  ...c,
});

describe('flags model (DT10b B6)', () => {
  it('sorts active flags first, newest number first', () => {
    const rows = [
      { state: 'archived' as const, number: 9 },
      { state: 'active' as const, number: 1 },
      { state: 'active' as const, number: 4 },
    ];
    expect(sortFlags(rows).map((r) => r.number)).toEqual([4, 1, 9]);
  });

  it('writes a rule in words', () => {
    expect(ruleText({ id: 'a', kind: 'force', value: true })).toBe('Force true');
    expect(ruleText({ id: 'a', kind: 'rollout', value: 21, coverage: 0.5 })).toBe(
      'Rollout 50% to 21',
    );
    expect(ruleText({ id: 'a', kind: 'experiment', experiment: 'AB-14' })).toBe('Experiment AB-14');
    expect(ruleText({ id: 'a', kind: 'force', value: 'x', condition: { plan: 'pro' } })).toBe(
      'Force x for matching units',
    );
  });

  it('parses a value in the flag type', () => {
    expect(parseValue('boolean', 'true')).toEqual({ ok: true, value: true });
    expect(parseValue('boolean', 'maybe').ok).toBe(false);
    expect(parseValue('number', ' 30 ')).toEqual({ ok: true, value: 30 });
    expect(parseValue('number', '').ok).toBe(false);
    expect(parseValue('string', ' a ')).toEqual({ ok: true, value: ' a ' });
    expect(parseValue('json', '{"a":1}')).toEqual({ ok: true, value: { a: 1 } });
    expect(parseValue('json', '{').ok).toBe(false);
    expect(valueText('')).toBe('""');
    expect(valueText({ a: 1 })).toBe('{"a":1}');
  });

  it('summarises a change whatever its shape', () => {
    expect(changeSummary(change({ before: null, after: { state: 'active' } }))).toBe(
      'Flag created',
    );
    expect(
      changeSummary(
        change({ environment: 'production', before: { killed: false }, after: { killed: true } }),
      ),
    ).toBe('Kill switch turned on');
    expect(
      changeSummary(
        change({ environment: 'production', before: { killed: true }, after: { killed: false } }),
      ),
    ).toBe('Kill switch cleared');
    expect(
      changeSummary(change({ before: { state: 'active' }, after: { state: 'archived' } })),
    ).toBe('Flag archived');
    expect(
      changeSummary(
        change({ environment: 'staging', before: { rules: [] }, after: { rules: [{}] } }),
      ),
    ).toBe('Rules changed (0 to 1)');
    expect(changeSummary(change({ environment: 'staging', before: 1, after: 2 }))).toBe('Changed');
  });
});
