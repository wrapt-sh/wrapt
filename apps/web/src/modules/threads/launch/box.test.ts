import { describe, expect, it } from 'vitest';
import { boxOf } from './ThreadLaunchControls';

/* Home's pills as a thread's `task` and `context` (plan E3, E16). */
describe('boxOf', () => {
  const pills = [
    { ref: 'M-41', kind: 'meeting', title: 'Growth sync' },
    { ref: 'T-205', kind: 'task', title: 'Quality Check' },
    { ref: 'T-12', kind: 'task', title: 'Old onboarding checklist' },
    { ref: 'C-7', kind: 'company', title: null },
  ];

  it('makes the first task pill the task and every other pill context, in order', () => {
    expect(boxOf('Go', pills, true)).toEqual({
      text: 'Go',
      task: { ref: 'T-205', title: 'Quality Check' },
      context: ['M-41', 'T-12', 'C-7'],
    });
  });

  it('sends every pill as context while Tasks is off', () => {
    expect(boxOf('Go', pills, false)).toEqual({
      text: 'Go',
      task: null,
      context: ['M-41', 'T-205', 'T-12', 'C-7'],
    });
  });

  it('has no task and no context without pills', () => {
    expect(boxOf('', [], true)).toEqual({ text: '', task: null, context: [] });
  });
});
