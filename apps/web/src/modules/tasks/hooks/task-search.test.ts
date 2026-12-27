import { describe, expect, it } from 'vitest';
import { GROUPS, PROPERTIES, taskSearchSchema } from './task-search';

describe('Task search validation (B1)', () => {
  it('accepts the WK1c groups and local due views', () => {
    for (const group of ['label', 'parent', 'due'])
      expect(taskSearchSchema.parse({ group })).toEqual({ group });
    for (const builtin of ['due_today', 'due_this_week'])
      expect(taskSearchSchema.parse({ builtin })).toEqual({ builtin });
  });
  it('keeps an explicit empty saved filter distinct from a missing q', () => {
    expect(taskSearchSchema.parse({ saved: 'saved-tasks', q: '' })).toEqual({
      saved: 'saved-tasks',
      q: '',
    });
    expect(taskSearchSchema.parse({ saved: 'saved-tasks' })).not.toHaveProperty('q');
  });

  it('validates every D16 parameter and catches bad values', () => {
    expect(
      taskSearchSchema.parse({
        view: 'bad',
        builtin: 'bad',
        owner: 'other',
        group: 'labels',
        order: 'bad order!',
        done: '3d',
        type: {},
        q: [],
        props: 'bad',
        suggested: 'no',
        saved: {},
        new: 0,
        evil: 'x',
      }),
    ).toEqual({});
    expect(
      taskSearchSchema.parse({
        view: 'list',
        builtin: 'overdue',
        owner: 'none',
        type: 'dev',
        q: 2026,
        group: 'priority',
        order: 'manual',
        done: 'all',
        suggested: 1,
        props: 'priority,due',
        saved: 'view-1',
        new: '1',
      }),
    ).toMatchObject({
      view: 'list',
      builtin: 'overdue',
      owner: 'none',
      type: 'dev',
      q: '2026',
      group: 'priority',
      order: 'manual',
      done: 'all',
      suggested: 1,
      props: 'priority,due',
      saved: 'view-1',
      new: 1,
    });
  });
});

describe('removed Project search state (PJ8d)', () => {
  const one = '0192f3a0-0000-7000-8000-00000000e101';
  it('no longer lists Project as a group or a visible property', () => {
    expect(GROUPS).not.toContain('project');
    expect(PROPERTIES).not.toContain('project');
  });
  it.each([one, 'none', 'all', `${one},none`])('drops a legacy project=%s URL param', (project) => {
    expect(taskSearchSchema.parse({ project, view: 'list' })).toEqual({ view: 'list' });
  });
  it('drops a legacy group=project so the view falls back to its default grouping', () => {
    expect(taskSearchSchema.parse({ group: 'project', view: 'list' })).toEqual({ view: 'list' });
  });
  it('strips project from a legacy props list and keeps the rest', () => {
    expect(taskSearchSchema.parse({ props: 'priority,project,due' })).toEqual({
      props: 'priority,due',
    });
    expect(taskSearchSchema.parse({ props: 'project' })).toEqual({ props: '' });
  });
  it('still drops a props list with another unknown property', () => {
    expect(taskSearchSchema.parse({ props: 'priority,nope' })).toEqual({});
  });

  it('accepts any PREFIX-n ref in from and a person id in owner (F3-1, F3-5)', () => {
    const owner = '0192f3a0-0000-7000-8000-000000000042';
    expect(taskSearchSchema.parse({ new: 1, from: 'FF-3', owner })).toMatchObject({
      from: 'FF-3',
      owner,
    });
    expect(taskSearchSchema.parse({ from: 'T-1]]', owner: 'someone' })).toEqual({});
  });
  it.each(['L-3/run-42', 'M-41@01:40', 'N-4#b7f3', 'T-205'])(
    'keeps the ADR-0008 reference %s in from (F3-1)',
    (from) => {
      expect(taskSearchSchema.parse({ new: 1, from })).toMatchObject({ from });
    },
  );
  it.each(['T-1]]', 'nope', 'T-', 'stripe:src:cus_1', 'T-1 T-2'])(
    'drops the malformed from %s',
    (from) => {
      expect(taskSearchSchema.parse({ new: 1, from }).from).toBeUndefined();
    },
  );
});
