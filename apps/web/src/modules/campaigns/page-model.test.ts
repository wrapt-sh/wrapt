import { describe, expect, it } from 'vitest';
import {
  budgetLevel,
  describeSpendChange,
  descriptionMarkdown,
  goalChanged,
  goalNeedsReason,
  goalReplacement,
  isHttpUrl,
  taskGlyph,
  toDescription,
  utmValue,
} from './page-model';
import type { Goal } from './types';

const goal: Goal = {
  version: 1,
  metric_key: 'MET-3',
  metric_name: 'Signups',
  metric_version: 1,
  model: 'first',
  lookback_days: 30,
  curve: null,
  target: 50,
  direction: 'up',
  due_date: '2026-11-20',
  window_days: 30,
  secondary: [],
  guardrails: [],
  set_by: { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' },
  reason: null,
  set_at: '2026-10-01T09:00:00Z',
};

describe('goalReplacement', () => {
  const typed = {
    metric_key: 'MET-3',
    target: 80,
    direction: 'up' as const,
    due_date: '2026-11-20',
    window_days: 30 as const,
  };

  it('carries the model, secondary metrics and guardrails of the current goal', () => {
    const current: Goal = {
      ...goal,
      model: 'influenced',
      secondary: [{ metric_key: 'MET-9' }],
      guardrails: [{ metric_key: 'MET-5', max: 3 }],
    };
    expect(goalReplacement(current, typed, '  Partner dropped out ')).toEqual({
      ...typed,
      model: 'influenced',
      secondary: [{ metric_key: 'MET-9' }],
      guardrails: [{ metric_key: 'MET-5', max: 3 }],
      reason: 'Partner dropped out',
    });
  });

  it('is only the typed fields for a first goal, with no empty reason', () => {
    expect(goalReplacement(null, typed, '')).toEqual(typed);
  });
});

describe('description round trip', () => {
  it('stores Markdown as { markdown } and reads it back', () => {
    expect(toDescription('# Plan')).toEqual({ markdown: '# Plan' });
    expect(descriptionMarkdown({ markdown: '# Plan' })).toBe('# Plan');
  });
  it('clears an empty description and reads a foreign document as empty', () => {
    expect(toDescription('  \n')).toBeNull();
    expect(descriptionMarkdown(null)).toBe('');
    expect(descriptionMarkdown({ type: 'doc' })).toBe('');
  });
});

describe('goal rules', () => {
  it('needs a reason once the campaign left draft and planned', () => {
    expect(goalNeedsReason('draft')).toBe(false);
    expect(goalNeedsReason('planned')).toBe(false);
    for (const s of ['live', 'paused', 'stopped', 'completed', 'measuring'] as const)
      expect(goalNeedsReason(s)).toBe(true);
  });
  it('sees a change in any field and a first goal as a change', () => {
    const same = {
      metric_key: 'MET-3',
      target: 50,
      direction: 'up' as const,
      due_date: '2026-11-20',
      window_days: 30 as const,
    };
    expect(goalChanged(goal, same)).toBe(false);
    expect(goalChanged(goal, { ...same, target: 60 })).toBe(true);
    expect(goalChanged(goal, { ...same, window_days: 90 })).toBe(true);
    expect(goalChanged(null, same)).toBe(true);
  });
});

describe('spend history', () => {
  it('describes each changed field with the old and new value', () => {
    expect(
      describeSpendChange({
        from: { amount: { amount_minor: 10000, currency: 'USD' }, note: null },
        to: { amount: { amount_minor: 12050, currency: 'USD' }, note: 'Retargeting' },
      }),
    ).toEqual(['Amount: $100 \u2192 $120.50', 'Note: empty \u2192 Retargeting']);
  });
});

describe('small helpers', () => {
  it('marks the budget meter hot above 85 percent and full above the plan', () => {
    expect(budgetLevel(0.5)).toBeUndefined();
    expect(budgetLevel(0.9)).toBe('hot');
    expect(budgetLevel(1.2)).toBe('full');
  });
  it('maps task statuses to glyphs', () => {
    expect(taskGlyph('suggested')).toBe('backlog');
    expect(taskGlyph('doing')).toBe('doing');
    expect(taskGlyph('weird')).toBe('todo');
  });
  it('normalizes utm values and checks destinations', () => {
    expect(utmValue(' LinkedIn Ads ')).toBe('linkedin-ads');
    expect(isHttpUrl('https://acme.example/pricing')).toBe(true);
    expect(isHttpUrl('acme.example')).toBe(false);
    expect(isHttpUrl('ftp://acme.example')).toBe(false);
  });
});
