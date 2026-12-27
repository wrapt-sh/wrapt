import { renderHook } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { BuiltInView } from '../types';
import { useTaskView } from './use-task-view';
import { dueLabel, isOverdue } from '../model/dates';
import { serializeView } from '../query/request';

vi.mock('@tanstack/react-router', () => ({
  useRouteContext: () => ({
    shell: {
      bootstrap: {
        preferences: { time_zone: 'Pacific/Kiritimati' },
        user: { timezone: 'Pacific/Pago_Pago' },
      },
    },
  }),
}));
afterEach(() => {
  vi.useRealTimers();
});
describe('Tasks profile clock', () => {
  it('keeps All tasks on the server defaults without sending a synthetic built-in or saving one', () => {
    const builtin: BuiltInView = {
      id: 'all_tasks',
      name: 'All tasks',
      query: {},
      layout: { view: 'board', base_view: null, completed_window: '14d' },
    };
    const { result } = renderHook(() => useTaskView({}, builtin));
    expect(result.current.request).not.toHaveProperty('view');
    expect(result.current.request.completed_window).toBe('14d');
    expect(serializeView(result.current.viewState).layout.base_view).toBeNull();
  });

  it('saves the effective default built-in as the base view (M2)', () => {
    const builtin: BuiltInView = {
      id: 'all_open',
      name: 'All open',
      query: {},
      layout: { view: 'list' },
    };
    const { result } = renderHook(() => useTaskView({}, builtin));
    expect(serializeView(result.current.viewState).layout.base_view).toBe('all_open');
  });
  it('uses the same profile day for outbound filters, due labels and overdue styling', () => {
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(new Date('2026-10-24T10:30:00Z'));
    const builtin: BuiltInView = {
      id: 'due_today',
      name: 'Due today',
      query: { filter: { field: 'due', op: 'eq', value: { relative: 'today' } } },
      layout: { view: 'list' },
    };
    const { result } = renderHook(() =>
      useTaskView({ builtin: 'due_today', q: 'due:today' }, builtin),
    );
    const { zone, now, request } = result.current;
    expect(zone).toBe('Pacific/Kiritimati');
    expect(request.filter).toEqual({ field: 'due', op: 'eq', value: '2026-10-25' });
    expect(request.view).toBe('due_today');
    expect(dueLabel('2026-10-25', now, zone)).toBe('Today');
    expect(isOverdue('2026-10-24', 'todo', now, zone)).toBe(true);
  });
  it('keeps the assignee filter in the type-count request and drops only the type', () => {
    const builtin: BuiltInView = {
      id: 'all_tasks',
      name: 'All tasks',
      query: {},
      layout: { view: 'board', base_view: null, completed_window: '14d' },
    };
    const { result } = renderHook(() => useTaskView({ owner: 'me', type: 'dev' }, builtin));
    expect(result.current.request.filter).toEqual({
      and: [
        { field: 'type', op: 'eq', value: 'dev' },
        { field: 'assignee', op: 'eq', value: '@me' },
      ],
    });
    expect(result.current.countsRequest.filter).toEqual({
      field: 'assignee',
      op: 'eq',
      value: '@me',
    });
    expect(serializeView(result.current.viewState).query.filter).toEqual(
      result.current.request.filter,
    );
  });
});
