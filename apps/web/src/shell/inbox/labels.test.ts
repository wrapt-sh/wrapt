import { describe, expect, it } from 'vitest';
import { classLabels, severityLabels, tabLabels, emptyStates } from './labels';
describe('Inbox labels @SHL-FR-50', () => {
  it('names every class, severity, tab and empty state', () => {
    expect(Object.values(classLabels)).toEqual([
      'Assignments',
      'Mentions',
      'Review requests',
      'Action items',
      'Decisions due',
      'Alerts',
    ]);
    expect(severityLabels).toEqual({ bad: 'Urgent', warn: 'Warning', info: 'Info' });
    expect(tabLabels).toEqual({
      all: 'All',
      needs_action: 'Needs action',
      mentions: 'Mentions',
      review: 'Review',
      done: 'Done',
      snoozed: 'Snoozed',
    });
    expect(emptyStates.needs_action).toBe('Nothing needs you');
    expect(Object.keys(emptyStates)).toEqual(Object.keys(tabLabels));
    expect(Object.values(emptyStates).every(Boolean)).toBe(true);
  });
});
