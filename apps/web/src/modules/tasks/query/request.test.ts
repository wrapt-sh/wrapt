import { describe, expect, it } from 'vitest';
import {
  buildRequest,
  restoreSavedView,
  serializeView,
  isSavedViewModified,
  sortForOrder,
} from './request';
import type { BuiltInView, Filter, SavedTaskView } from '../types';
import { taskSearchSchema } from '../hooks/task-search';
const viewer = { now: new Date('2026-10-24T00:30:00Z'), zone: 'America/Los_Angeles' };
const builtin = (
  id: string,
  filter: Filter,
  extra: Partial<BuiltInView['layout']> = {},
): BuiltInView => ({
  id,
  name: id,
  query: { filter },
  layout: {
    view: 'board',
    completed_window: '14d',
    include_suggested: false,
    base_view: null,
    properties: [],
    ...extra,
  },
});
const all = builtin('all_open', {
  field: 'status_category',
  op: 'in',
  value: ['backlog', 'unstarted', 'started'],
});
describe('WK1c group and relative URL round trip', () => {
  it.each([
    ['label', 'labels'],
    ['parent', 'parent'],
    ['due', 'due'],
  ])('maps %s to %s and back in saved views', (url, wire) => {
    expect(
      buildRequest({ builtin: all, url: { view: 'list', group: url }, viewer }).group_by?.field,
    ).toBe(wire);
    const stored = serializeView({ url: { view: 'list', group: url } });
    expect(stored.query.group_by?.field).toBe(wire);
    expect(restoreSavedView({ id: 'saved', ...stored }).url.group).toBe(url);
  });
  it('keeps end_of_week relative when saving and resolves it only in the request', () => {
    const state = { url: { view: 'list' as const, q: 'due<=end_of_week' } };
    expect(serializeView(state).query.filter).toEqual({
      field: 'due',
      op: 'lte',
      value: { relative: 'end_of_week' },
    });
    expect(JSON.stringify(buildRequest({ builtin: all, url: state.url, viewer }))).toContain(
      '2026-10-25',
    );
  });
});
const cases: BuiltInView[] = [
  all,
  builtin('my_assigned', { field: 'assignee', op: 'eq', value: '@me' }),
  builtin('my_created', { field: 'creator', op: 'eq', value: '@me' }),
  builtin('my_subscribed', { field: 'subscribed', op: 'eq', value: true }),
  builtin(
    'suggested',
    { field: 'status', op: 'eq', value: 'suggested' },
    { view: 'list', include_suggested: true },
  ),
  builtin('overdue', { field: 'due', op: 'lt', value: { relative: 'today' } }),
  builtin('blocked', { field: 'blocked', op: 'eq', value: true }),
  builtin(
    'recently_completed',
    { field: 'status', op: 'eq', value: 'done' },
    { completed_window: '7d' },
  ),
  builtin('canceled', { field: 'status', op: 'eq', value: 'canceled' }),
  builtin('archived', { field: 'archived_at', op: 'lt', value: { relative: 'tomorrow' } }),
];
describe('request builder (A5, D6)', () => {
  it('builds a decimal comparison request (M1)', () => {
    expect(
      buildRequest({
        builtin: all,
        url: { view: 'list', q: 'custom.expected_effect>=0.25' },
        viewer,
      }).filter,
    ).toMatchObject({ field: 'custom.expected_effect', op: 'gte', value: 0.25 });
  });
  it.each(['due_this_week', 'overdue'])(
    'preserves the full user filter budget under %s (M2)',
    (id) => {
      const base = builtin(
        id,
        {
          and: [
            { field: 'status', op: 'not_in', value: ['done', 'canceled'] },
            { field: 'due', op: id === 'overdue' ? 'lt' : 'gte', value: { relative: 'today' } },
            ...(id === 'due_this_week'
              ? [{ field: 'due', op: 'lte' as const, value: { relative: 'end_of_week' } }]
              : []),
          ],
        },
        { view: 'list' },
      );
      const request = buildRequest({
        builtin: base,
        url: { view: 'list', q: Array.from({ length: 20 }, () => 'title:Ticket').join(' ') },
        viewer,
      });
      expect(request.filter).toEqual({
        and: Array.from({ length: 20 }, () => ({
          field: 'title',
          op: 'contains',
          value: 'Ticket',
        })),
      });
      expect(request.view).toBe(id);
    },
  );
  it('restores server defaults when generated layout members are omitted (H1)', () => {
    const minimal: BuiltInView = {
      id: 'all_open',
      name: 'All open',
      query: {},
      layout: { view: 'list' },
    };
    expect(restoreSavedView(minimal).url).toMatchObject({
      view: 'list',
      done: '14d',
      suggested: false,
      builtin: null,
      props: [],
    });
    expect(buildRequest({ builtin: minimal, url: {}, viewer }).completed_window).toBe('14d');
  });
  it.each(cases)('uses the server’s built-in %j', (view) => {
    const request = buildRequest({ builtin: view, url: { view: 'list', group: 'none' }, viewer });
    expect(request.filter).toBeUndefined();
    expect(request.completed_window).toBe(view.layout.completed_window);
    expect(request.view).toBe(view.id);
    expect(request.group_by).toBeUndefined();
    if (view.id === 'suggested')
      expect(request).toMatchObject({ include_suggested: true, limit: 25 });
  });
  it('ANDs URL conditions and forces status grouping and suggestion exclusion on boards', () => {
    expect(
      buildRequest({
        builtin: all,
        url: {
          type: 'ab',
          owner: 'none',
          q: 'blocked:true checkout',
          done: 'all',
          suggested: true,
          group: 'assignee',
        },
        viewer,
      }),
    ).toEqual({
      filter: {
        and: [
          { field: 'type', op: 'eq', value: 'ab' },
          { field: 'assignee', op: 'is_null' },
          { field: 'blocked', op: 'eq', value: true },
        ],
      },
      text: 'checkout',
      view: 'all_open',
      include_suggested: false,
      sort: [
        { field: 'priority_rank', dir: 'asc' },
        { field: 'rank', dir: 'asc' },
      ],
      group_by: { field: 'status', per_group_limit: 100 },
      completed_window: 'all',
    });
    expect(
      buildRequest({
        builtin: all,
        url: { view: 'list', owner: 'me', group: 'assignee', order: 'manual' },
        viewer,
      }),
    ).toMatchObject({
      filter: { field: 'assignee', op: 'eq', value: '@me' },
      group_by: { field: 'assignee', per_group_limit: 100 },
      sort: [{ field: 'rank', dir: 'asc' }],
    });
  });
  it.each([
    ['due', 'due', 'asc'],
    ['created_at', 'created_at', 'desc'],
    ['updated_at', 'updated_at', 'desc'],
    ['title', 'title', 'asc'],
  ])('maps %s to server sort keys', (order, field, dir) => {
    expect(sortForOrder(order)).toEqual([{ field, dir }]);
  });
  it('rejects invalid DSL without issuing a different query', () => {
    expect(() => buildRequest({ builtin: all, url: { q: 'blocked:yes' }, viewer })).toThrow();
  });
});

describe('saved views (A5, D6)', () => {
  it.each(['asc', 'desc'] as const)(
    'restores, requests and resaves decimal %s sorting through URL state (M1)',
    (dir) => {
      const original: SavedTaskView = {
        id: 'decimal-view',
        query: { sort: [{ field: 'custom.expected_effect', dir }] },
        layout: {
          view: 'list',
          completed_window: '14d',
          include_suggested: false,
          base_view: null,
          properties: [],
        },
      };
      const restored = restoreSavedView(original);
      const params = new URLSearchParams({ order: restored.url.order ?? '' });
      const url = {
        ...restored.url,
        order: taskSearchSchema.parse(Object.fromEntries(params)).order ?? 'priority',
      };
      expect(url.order).toBe(`${dir === 'desc' ? '-' : ''}custom.expected_effect`);
      expect(buildRequest({ builtin: all, saved: original, url, viewer }).sort).toEqual(
        original.query.sort,
      );
      expect(serializeView({ ...restored, url }).query.sort).toEqual(original.query.sort);
      expect(isSavedViewModified(original, { ...restored, url })).toBe(false);
    },
  );
  it('keeps a saved built-in base separate through restore, request and save (M2)', () => {
    const original: SavedTaskView = {
      id: 'due-view',
      query: { filter: { field: 'title', op: 'contains', value: 'Ticket' } },
      layout: {
        view: 'list',
        base_view: 'due_this_week',
        include_suggested: true,
        completed_window: 'all',
      },
    };
    const restored = restoreSavedView(original);
    const request = buildRequest({ builtin: all, saved: original, url: restored.url, viewer });
    expect(request).toMatchObject({
      view: 'due_this_week',
      filter: original.query.filter,
      include_suggested: true,
      completed_window: 'all',
    });
    expect(serializeView(restored)).toMatchObject({
      query: { filter: original.query.filter },
      layout: original.layout,
    });
  });
  const saved: SavedTaskView = {
    id: 'view-1',
    query: {
      filter: { field: 'custom.kind', op: 'eq', value: 'bug' },
      text: 'checkout',
      sort: [{ field: 'updated_at', dir: 'desc' }],
      group_by: { field: 'priority', per_group_limit: 100 },
    },
    layout: {
      view: 'list',
      completed_window: '30d',
      include_suggested: true,
      base_view: 'all_open',
      properties: ['due', 'labels'],
    },
  };
  it('restores structured filters AND free text on a fresh saved URL', () => {
    const restored = restoreSavedView(saved);
    expect(restored.url).toMatchObject({
      saved: 'view-1',
      q: 'custom.kind:bug "checkout"',
      group: 'priority',
      order: 'updated_at',
      done: '30d',
      suggested: true,
      props: ['due', 'labels'],
    });
    expect(buildRequest({ builtin: all, saved, url: { saved: saved.id }, viewer })).toMatchObject({
      filter: saved.query.filter,
      view: 'all_open',
      text: 'checkout',
      sort: saved.query.sort,
      group_by: saved.query.group_by,
      completed_window: '30d',
      include_suggested: true,
    });
    expect(serializeView(restored)).toEqual({ query: saved.query, layout: saved.layout });
    expect(isSavedViewModified(saved, restored)).toBe(false);
    expect(isSavedViewModified(saved, { ...restored, url: { ...restored.url, done: '7d' } })).toBe(
      true,
    );
  });
  it('keeps a non-DSL condition fixed and preserves free text and every layout option', () => {
    const structured: SavedTaskView = {
      ...saved,
      query: {
        ...saved.query,
        filter: {
          or: [
            { field: 'assignee', op: 'is_null' },
            { field: 'labels', op: 'contains_any', value: ['checkout'] },
          ],
        },
      },
    };
    const restored = restoreSavedView(structured);
    expect(restored.savedCondition).toEqual(structured.query.filter);
    expect(restored.url.q).toBe('"checkout"');
    expect(
      buildRequest({ builtin: all, saved: structured, url: { saved: structured.id }, viewer }),
    ).toMatchObject({
      filter: structured.query.filter,
      view: 'all_open',
      text: 'checkout',
      completed_window: '30d',
      include_suggested: true,
    });
    expect(serializeView(restored)).toEqual({ query: structured.query, layout: structured.layout });
    expect(restoreSavedView(structured)).toEqual(restored);
  });
  it('keeps saved dates relative and URL edits authoritative after restoration', () => {
    const dated = {
      ...saved,
      query: {
        ...saved.query,
        filter: { field: 'due', op: 'lt', value: { relative: 'today' } } as Filter,
      },
    };
    const restored = restoreSavedView(dated);
    expect(serializeView(restored).query.filter).toEqual(dated.query.filter);
    expect(
      buildRequest({
        builtin: all,
        saved: dated,
        url: { ...restored.url, q: 'title:billing', done: 'all' },
        viewer,
      }),
    ).toMatchObject({
      filter: { field: 'title', op: 'contains', value: 'billing' },
      view: 'all_open',
      completed_window: 'all',
    });
  });
});

describe('request filter from the URL', () => {
  const requestFilter = (url: Parameters<typeof buildRequest>[0]['url']) =>
    buildRequest({ builtin: all, url, viewer }).filter;
  it('sends no filter when nothing is set', () => {
    expect(requestFilter({})).toBeUndefined();
  });
  it('combines owner, type and the typed filter', () => {
    expect(requestFilter({ owner: 'me', type: 'dev', q: 'status:todo' })).toEqual({
      and: [
        { field: 'type', op: 'eq', value: 'dev' },
        { field: 'assignee', op: 'eq', value: '@me' },
        { field: 'status', op: 'eq', value: 'todo' },
      ],
    });
  });
  it('filters by a person id in owner (F3-5)', () => {
    const person = '0192f3a0-0000-7000-8000-000000000042';
    expect(requestFilter({ owner: person })).toEqual({
      field: 'assignee',
      op: 'eq',
      value: person,
    });
  });
});

describe('saved views from before the Project property was removed (PJ8d)', () => {
  const one = '0192f3a0-0000-7000-8000-00000000e101';
  const two = '0192f3a0-0000-7000-8000-00000000e102';
  const layout = {
    view: 'list' as const,
    completed_window: '14d' as const,
    include_suggested: false,
    base_view: null,
    properties: [],
  };
  const savedWith = (filter: Filter | undefined, text?: string, group?: string): SavedTaskView => ({
    id: 'project-view',
    query: {
      ...(filter ? { filter } : {}),
      ...(text ? { text } : {}),
      ...(group ? { group_by: { field: group, per_group_limit: 100 } } : {}),
    },
    layout,
  });
  it.each<Filter>([
    { field: 'project', op: 'eq', value: one },
    { field: 'project', op: 'in', value: [one, two] },
    { field: 'project', op: 'is_null' },
    { field: 'project', op: 'neq', value: one },
    {
      or: [
        { field: 'project', op: 'eq', value: one },
        { field: 'project', op: 'is_null' },
      ],
    },
  ])('ignores a saved project condition and requests no project filter', (filter) => {
    const saved = savedWith(filter);
    const restored = restoreSavedView(saved);
    expect(restored.url).not.toHaveProperty('project');
    expect(restored.url.q).toBe('');
    expect(restored.savedCondition).toBeNull();
    expect(serializeView(restored).query.filter).toBeUndefined();
    expect(isSavedViewModified(saved, restored)).toBe(false);
    const request = buildRequest({ builtin: all, saved, url: { saved: saved.id }, viewer });
    expect(request.filter).toBeUndefined();
    expect(JSON.stringify(request)).not.toContain('project');
  });
  it('drops only the project term of a saved AND and keeps the rest editable', () => {
    const filter: Filter = {
      and: [
        { field: 'status', op: 'eq', value: 'todo' },
        { field: 'project', op: 'eq', value: one },
      ],
    };
    const restored = restoreSavedView(savedWith(filter, 'checkout'));
    expect(restored.url).toMatchObject({ q: 'status:todo "checkout"' });
    expect(restored.savedCondition).toBeNull();
    expect(serializeView(restored).query.filter).toEqual({
      field: 'status',
      op: 'eq',
      value: 'todo',
    });
  });
  it('keeps a saved condition that does not name the project', () => {
    const filter: Filter = { field: 'labels', op: 'contains_any', value: ['x'] };
    expect(serializeView(restoreSavedView(savedWith(filter))).query.filter).toEqual(filter);
  });
  it('falls back to no grouping for a saved group by project', () => {
    const saved = savedWith(undefined, undefined, 'project');
    const restored = restoreSavedView(saved);
    expect(restored.url.group).toBe('none');
    expect(serializeView(restored).query.group_by).toBeUndefined();
    const request = buildRequest({ builtin: all, saved, url: { saved: saved.id }, viewer });
    expect(request).not.toHaveProperty('group_by');
    expect(request.limit).toBe(100);
  });
  it('keeps a saved group by another field', () => {
    const restored = restoreSavedView(savedWith(undefined, undefined, 'priority'));
    expect(restored.url.group).toBe('priority');
  });
  const status: Filter = { field: 'status', op: 'eq', value: 'todo' };
  const priority: Filter = { field: 'priority', op: 'eq', value: 'high' };
  it('keeps the surviving branches of an OR that names the project', () => {
    const filter: Filter = { or: [{ field: 'project', op: 'eq', value: one }, status] };
    const restored = restoreSavedView(savedWith(filter));
    expect(serializeView(restored).query.filter).toEqual(status);
    const saved = savedWith(filter);
    const request = buildRequest({ builtin: all, saved, url: { saved: saved.id }, viewer });
    expect(request.filter).toEqual(status);
    expect(JSON.stringify(request)).not.toContain('project');
  });
  it('prunes project terms at every level and keeps the rest', () => {
    const filter: Filter = {
      and: [
        { or: [{ field: 'project', op: 'eq', value: one }, status, priority] },
        { field: 'labels', op: 'contains_any', value: ['x'] },
        { field: 'project', op: 'neq', value: two },
      ],
    };
    expect(serializeView(restoreSavedView(savedWith(filter))).query.filter).toEqual({
      and: [{ or: [status, priority] }, { field: 'labels', op: 'contains_any', value: ['x'] }],
    });
  });
  it('removes a group left empty and collapses a lone survivor', () => {
    const filter: Filter = {
      and: [
        {
          or: [
            { field: 'project', op: 'is_null' },
            { field: 'project', op: 'eq', value: one },
          ],
        },
        { and: [{ field: 'project', op: 'neq', value: two }] },
        { or: [{ and: [{ field: 'project', op: 'eq', value: one }, status] }, priority] },
      ],
    };
    expect(serializeView(restoreSavedView(savedWith(filter))).query.filter).toEqual({
      or: [status, priority],
    });
  });
  it('a filter made only of project terms becomes no filter', () => {
    const filter: Filter = {
      and: [
        { field: 'project', op: 'neq', value: one },
        {
          or: [
            { field: 'project', op: 'eq', value: two },
            { field: 'project', op: 'is_null' },
          ],
        },
      ],
    };
    const restored = restoreSavedView(savedWith(filter));
    expect(restored.savedCondition ?? null).toBeNull();
    expect(serializeView(restored).query.filter).toBeUndefined();
  });
  it('carries the surviving saved condition as before, not as the editable query', () => {
    const filter: Filter = { and: [{ field: 'project', op: 'neq', value: one }, status] };
    const saved = savedWith(filter, 'checkout');
    const restored = restoreSavedView(saved);
    expect(restored.savedCondition).toEqual(status);
    expect(restored.url.q).toBe('"checkout"');
    expect(isSavedViewModified(saved, restored)).toBe(false);
  });
  it('a pre-change link with an empty q still sends the surviving status filter', () => {
    const saved = savedWith({ and: [{ field: 'project', op: 'neq', value: one }, status] });
    const bare = buildRequest({ builtin: all, saved, url: { saved: saved.id }, viewer });
    const expanded = buildRequest({ builtin: all, saved, url: { saved: saved.id, q: '' }, viewer });
    expect(bare.filter).toEqual(status);
    expect(expanded.filter).toEqual(status);
  });
  it('ignores the removed project property in a saved view, so Reset clears Modified', () => {
    const saved: SavedTaskView = {
      ...savedWith(undefined),
      layout: { ...layout, properties: ['due', 'project'] },
    };
    const restored = restoreSavedView(saved);
    expect(restored.url.props).toEqual(['due']);
    const edited = { ...restored, url: { ...restored.url, props: ['due', 'type'] } };
    expect(isSavedViewModified(saved, edited)).toBe(true);
    const reset = { ...restored, url: { ...restored.url, props: ['due'] } };
    expect(isSavedViewModified(saved, reset)).toBe(false);
  });
});
