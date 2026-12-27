import { describe, expect, it } from 'vitest';
import {
  fmtDate,
  fmtDay,
  fmtN,
  outcomeOf,
  pct,
  shippedVariant,
  signedPct,
  statusPill,
} from './format';

describe('A/B format (DT10b)', () => {
  it('signs a lift with a plus and a true minus', () => {
    expect(signedPct(0.1234)).toBe('+12.3%');
    expect(signedPct(-0.031)).toBe('−3.1%');
    expect(signedPct(0.1234, 0)).toBe('+12%');
    expect(pct(0.0512, 2)).toBe('5.12%');
    expect(fmtN(4812.4)).toBe('4,812');
  });

  it('writes dates in UTC like the mockup', () => {
    expect(fmtDate('2026-10-06T08:00:00Z')).toBe('Oct 6');
    expect(fmtDay('2026-10-06T08:00:00Z')).toBe('Oct 6, 2026');
    expect(fmtDate(null)).toBe('');
  });

  it('names the status pill', () => {
    expect(statusPill('running', null)).toEqual({ kind: 'run', label: 'Running' });
    expect(statusPill('draft', null)).toEqual({ kind: 'draft', label: 'Draft' });
    expect(statusPill('review', null).label).toBe('In review');
    expect(statusPill('stopped', null).label).toBe('Stopped');
    expect(statusPill('decided', 'ship', 'B')).toEqual({ kind: 'ship', label: 'Shipped B' });
    expect(statusPill('decided', 'ship').label).toBe('Shipped');
    expect(statusPill('decided', 'rollback').label).toBe('Rolled back');
    expect(statusPill('decided', 'iterate').label).toBe('Iterating');
    expect(statusPill('archived', null).label).toBe('Archived');
  });

  it('keeps the decision object when registry row fields are merged over the full experiment', () => {
    // The entity ledger merges list rows (decision_outcome) over the detail record.
    const merged = {
      status: 'decided',
      decision_outcome: 'ship',
      decision: { outcome: 'ship', variant_key: 'B' },
    } as unknown as Parameters<typeof outcomeOf>[0];
    expect(outcomeOf(merged)).toBe('ship');
    expect(shippedVariant(merged)).toBe('B');
  });
});
