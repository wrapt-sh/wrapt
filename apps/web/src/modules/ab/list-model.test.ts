import { describe, expect, it } from 'vitest';
import { abSubtitle, effectiveTab, neighbour } from './list-model';
import { tabOf } from './format';
import type { ExperimentSummary } from './types';

const row = (key: string, status: ExperimentSummary['status']): ExperimentSummary =>
  ({ key, status }) as ExperimentSummary;

const items = [
  row('AB-5', 'running'),
  row('AB-4', 'review'),
  row('AB-3', 'draft'),
  row('AB-2', 'decided'),
  row('AB-1', 'stopped'),
  row('AB-0', 'archived'),
];

describe('list model (DT10b B2)', () => {
  it('puts draft and review under Drafts, and stopped, decided and archived under Past', () => {
    expect(items.map((i) => tabOf(i.status))).toEqual([
      'running',
      'drafts',
      'drafts',
      'past',
      'past',
      'past',
    ]);
  });

  it('words the sub line like the mockup', () => {
    expect(abSubtitle('2')).toBe('2 running · every test starts from a task');
  });

  it('moves j and k, clamped at both ends', () => {
    const keys = ['AB-5', 'AB-4', 'AB-3'];
    expect(neighbour(keys, undefined, 1)).toBe('AB-5');
    expect(neighbour(keys, 'AB-5', 1)).toBe('AB-4');
    expect(neighbour(keys, 'AB-3', 1)).toBe('AB-3');
    expect(neighbour(keys, 'AB-5', -1)).toBe('AB-5');
    expect(neighbour([], 'AB-5', 1)).toBeUndefined();
  });

  it('chooses the tab: the URL, then Running, then All for an open test that is not running', () => {
    expect(effectiveTab('past', 'running')).toBe('past');
    expect(effectiveTab(undefined, undefined)).toBe('running');
    expect(effectiveTab(undefined, 'running')).toBe('running');
    expect(effectiveTab(undefined, 'draft')).toBe('all');
    expect(effectiveTab(undefined, 'decided')).toBe('all');
  });
});
