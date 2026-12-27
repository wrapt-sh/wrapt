import { describe, expect, it } from 'vitest';
import { groupLabel, groupPrefill, groupKeyId } from './groups';
import { storyRows, storyTypes, storyViewer } from '../components/story-data';

const clock = { now: new Date('2026-10-26T00:30:00Z'), zone: 'America/Los_Angeles' };
describe('removed project group (PJ8d)', () => {
  it('is an unknown group: a neutral label and no prefill, never a project id', () => {
    expect(groupLabel('project-1', 'project', storyViewer, storyTypes)).toBe('Tasks');
    expect(groupPrefill('project-1', 'project', clock)).toEqual({});
  });
});
describe('group labels and new-task prefill (WK1c D12)', () => {
  it('names the viewer’s assignee group and keeps unknown person ids out of the header', () => {
    expect(groupLabel(storyViewer.id, 'assignee', storyViewer, storyTypes)).toBe(storyViewer.name);
    expect(groupLabel(null, 'assignee', storyViewer, storyTypes)).toBe('Unassigned');
    expect(groupLabel('person-2', 'assignee', storyViewer, storyTypes)).toBe('Unknown person');
  });

  it('names another person’s assignee group from the supplied directory lookup', () => {
    const people = new Map([
      ['person-2', { display_name: 'Tom Becker' }],
      ['invisible', null],
    ]);
    expect(groupLabel('person-2', 'assignee', storyViewer, storyTypes, [], people)).toBe(
      'Tom Becker',
    );
    expect(groupLabel('invisible', 'assignee', storyViewer, storyTypes, [], people)).toBe(
      'Unknown person',
    );
  });

  it('keeps multi-word labels and the null group safe and distinct in DOM ids', () => {
    expect(groupKeyId('Customer success')).not.toMatch(/\s/);
    expect(groupKeyId(null)).not.toBe(groupKeyId('null'));
    expect(groupKeyId(null)).not.toBe(groupKeyId(':'));
  });
  it.each([
    ['overdue', 'Overdue'],
    ['today', 'Today'],
    ['this_week', 'This week'],
    ['next_week', 'Next week'],
    ['later', 'Later'],
    ['earlier', 'Earlier'],
    [null, 'No due date'],
  ])('names due bucket %s', (key, label) => {
    expect(groupLabel(key, 'due', storyViewer, storyTypes)).toBe(label);
  });
  it('names label and parent groups, including a loaded parent title', () => {
    expect(groupLabel(null, 'labels', storyViewer, storyTypes)).toBe('No label');
    expect(groupLabel('Product', 'labels', storyViewer, storyTypes)).toBe('Product');
    expect(groupLabel(null, 'parent', storyViewer, storyTypes)).toBe('No parent');
    expect(groupLabel('T-99', 'parent', storyViewer, storyTypes)).toBe('T-99');
    expect(groupLabel('T-1', 'parent', storyViewer, storyTypes, storyRows)).toBe(
      'T-1 · Make onboarding easier to follow',
    );
  });
  it('prefills names and readable parents, with due dates in the profile week', () => {
    expect(groupPrefill('Product', 'labels', clock)).toEqual({ labels: ['Product'] });
    expect(groupPrefill('T-1', 'parent', clock)).toEqual({ parent: 'T-1' });
    expect(groupPrefill('today', 'due', clock)).toEqual({ due_date: '2026-10-25' });
    expect(groupPrefill('this_week', 'due', clock)).toEqual({ due_date: '2026-10-25' });
    expect(groupPrefill('next_week', 'due', clock)).toEqual({ due_date: '2026-11-01' });
    for (const key of ['later', 'overdue', 'earlier'])
      expect(groupPrefill(key, 'due', clock)).toEqual({});
    for (const group of ['labels', 'parent', 'due'])
      expect(groupPrefill(null, group, clock)).toEqual({});
  });
});
