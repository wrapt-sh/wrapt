import type { BuiltInView, GroupedPage, Task, TaskQueryRequest } from '@wrapt/api-client/platform';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { handlers } from './handlers';
import { MOCK_USERS } from './fixtures';
import { mockTasks, resetMockTasks } from './tasks';
import { mockFiles, resetMockFiles } from './files';
import { endMockSession, mockState, resetMockState, startMockSession } from './state';

const server = setupServer(...handlers);
const viewer = MOCK_USERS[0];
if (!viewer) throw new Error('Missing viewer fixture');
function task(key: string): Task {
  const fixture = mockTasks.items.get(key);
  if (!fixture) throw new Error(`Missing task fixture: ${key}`);
  return fixture;
}
let csrf = '';
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-10-24T10:30:00Z'));
  resetMockState();
  resetMockTasks();
  resetMockFiles();
  csrf = startMockSession(viewer.user.id).csrfToken;
  mockState.preferences.time_zone = 'Pacific/Kiritimati';
  const template = task('T-1');
  mockTasks.items.clear();
  for (let n = 1; n <= 4; n++) {
    const key = `T-${String(n)}`;
    mockTasks.items.set(key, {
      ...structuredClone(template),
      key,
      ref: key,
      number: n,
      id: crypto.randomUUID(),
      status: 'todo',
      labels: [],
      parent: null,
      due_date: null,
      visibility: 'org',
      deleted_at: null,
      archived_at: null,
    });
  }
});
afterEach(() => {
  endMockSession();
  vi.useRealTimers();
});
const base = 'http://localhost:3000/api/v1';
async function query(body: TaskQueryRequest): Promise<GroupedPage> {
  const response = await fetch(`${base}/tasks:query`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf },
    body: JSON.stringify(body),
  });
  expect(response.status).toBe(200);
  return response.json() as Promise<GroupedPage>;
}
describe('WK1c task mocks', () => {
  it('rejects 21 user conditions even when using a separately budgeted built-in (M2)', async () => {
    const response = await fetch(`${base}/tasks:query`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf },
      body: JSON.stringify({
        view: 'due_this_week',
        filter: {
          and: Array.from({ length: 21 }, () => ({
            field: 'title',
            op: 'contains',
            value: 'Ticket',
          })),
        },
      }),
    });
    expect(response.status).toBe(400);
    expect(await response.json()).toMatchObject({ code: 'invalid_query' });
  });
  it.each(['due_this_week', 'overdue'])(
    'queries %s with the full user budget with the view id separate from the user budget (M2)',
    async (id) => {
      const views = (await (await fetch(`${base}/tasks/views`)).json()) as BuiltInView[];
      const builtin = views.find((view) => view.id === id);
      if (!builtin) throw new Error('Missing built-in view');
      task('T-1').due_date = id === 'overdue' ? '2026-10-24' : '2026-10-25';
      task('T-2').due_date = '2026-10-26';
      task('T-3').due_date = task('T-1').due_date ?? null;
      task('T-3').status = 'done';
      for (const row of mockTasks.items.values()) row.title = 'Ticket';
      // The literal request the tasks module's buildRequest emits (proved in
      // modules/tasks/query/request.test.ts): the view id travels separately and the
      // 20 user conditions fill the whole user budget.
      const request: TaskQueryRequest = {
        view: id,
        filter: {
          and: Array.from({ length: 20 }, () => ({
            field: 'title',
            op: 'contains' as const,
            value: 'Ticket',
          })),
        },
        sort: [
          { field: 'priority_rank', dir: 'asc' },
          { field: 'rank', dir: 'asc' },
        ],
        limit: 100,
        completed_window: '14d',
        include_suggested: false,
      };
      const response = await fetch(`${base}/tasks:query`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf },
        body: JSON.stringify(request),
      });
      expect(response.status).toBe(200);
      const page = (await response.json()) as { items: Task[] };
      expect(page.items.map((row) => row.key)).toEqual(['T-1']);
      expect(request.view).toBe(id);
      expect(request.filter && 'and' in request.filter && request.filter.and).toHaveLength(20);
    },
  );
  it('groups every label occurrence, pages one group, and orders names with null last', async () => {
    task('T-1').labels = ['Zulu', 'alpha'].map((name) => ({
      id: name,
      name,
      color: '',
    }));
    task('T-2').labels = [{ id: 'alpha', name: 'alpha', color: '' }];
    const page = await query({ group_by: { field: 'labels', per_group_limit: 1 } });
    expect(page.groups.map((g) => [g.key, g.count])).toEqual([
      ['alpha', 2],
      ['Zulu', 1],
      [null, 2],
    ]);
    const first = page.groups[0];
    if (!first) throw new Error('Missing first label group');
    const next = await query({
      group_by: { field: 'labels', per_group_limit: 1, group_key: 'alpha' },
      cursor: first.next_cursor,
    });
    expect(next.groups[0]?.items[0]?.key).not.toBe(first.items[0]?.key);
    expect(page.groups[1]?.items[0]?.labels).toHaveLength(2);
  });
  it('groups due dates in the profile zone with closed tasks in earlier', async () => {
    Object.assign(task('T-1'), { due_date: '2026-10-24' });
    Object.assign(task('T-2'), { due_date: '2026-10-25' });
    Object.assign(task('T-3'), {
      due_date: '2026-10-24',
      status: 'done',
      completed_at: new Date().toISOString(),
    });
    expect((await query({ group_by: { field: 'due' } })).groups.map((g) => g.key)).toEqual([
      'overdue',
      'today',
      'earlier',
      null,
    ]);
    mockState.preferences.time_zone = 'Pacific/Pago_Pago';
    expect((await query({ group_by: { field: 'due' } })).groups.map((g) => g.key)).toEqual([
      'this_week',
      null,
    ]);
  });
  it('orders parent keys numerically and hides unreadable parents', async () => {
    const template = task('T-1');
    for (const number of [10, 20]) {
      const key = `T-${String(number)}`;
      mockTasks.items.set(key, {
        ...structuredClone(template),
        id: crypto.randomUUID(),
        key,
        ref: key,
        number,
      });
    }
    task('T-1').parent = 'T-20';
    task('T-2').parent = 'T-10';
    expect((await query({ group_by: { field: 'parent' } })).groups.map((g) => g.key)).toEqual([
      'T-10',
      'T-20',
      null,
    ]);
    Object.assign(task('T-10'), { visibility: 'restricted', principals: [] });
    expect((await query({ group_by: { field: 'parent' } })).groups.map((g) => g.key)).toEqual([
      'T-20',
      null,
    ]);
  });
  it('batch-resolves task titles from the live store without leaking restricted parents (M3)', async () => {
    Object.assign(task('T-2'), { visibility: 'restricted', principals: [] });
    const response = await fetch(`${base}/refs:resolve?refs=T-1,T-2,T-999`);
    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({
      items: [
        { ref: 'T-1', state: 'active', title: task('T-1').title },
        { ref: 'T-2', state: 'restricted', title: null },
        { ref: 'T-999', state: 'unavailable', title: null },
      ],
    });
  });
  it('lists the two due views and resolves their relative dates in the profile zone', async () => {
    const views = (await (await fetch(`${base}/tasks/views`)).json()) as BuiltInView[];
    expect(views).toHaveLength(12);
    expect(views.map((v) => v.name)).toEqual(
      expect.arrayContaining(['Due today', 'Due this week']),
    );
    task('T-1').due_date = '2026-10-25';
    task('T-2').due_date = '2026-10-26';
    for (const view of ['due_today', 'due_this_week']) {
      const response = await fetch(`${base}/tasks:query`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf },
        body: JSON.stringify({ view }),
      });
      const page = (await response.json()) as { items: Task[] };
      expect(page.items.map((t) => t.key)).toEqual(['T-1']);
    }
  });
  it('embeds only ready owner files in every full task response, and null when unavailable', async () => {
    const id = crypto.randomUUID();
    mockFiles.items.set(id, {
      id,
      owner_ref: 'T-1',
      purpose: 'attachment',
      filename: 'brief.txt',
      content_type: 'text/plain',
      size_bytes: 5,
      sha256: null,
      status: 'ready',
      legal_hold: false,
      created_at: new Date().toISOString(),
      created_by: viewer.user.id,
      agent_ref: null,
      content_url: `/api/v1/files/${id}/content`,
    });
    const task = (await (await fetch(`${base}/tasks/T-1`)).json()) as Task;
    expect(task.attachments).toMatchObject([{ id, filename: 'brief.txt' }]);
    const file = mockFiles.items.get(id);
    if (!file) throw new Error('Missing file fixture');
    file.status = 'deleted';
    expect(((await (await fetch(`${base}/tasks/T-1`)).json()) as Task).attachments).toEqual([]);
    mockTasks.files.unavailable = true;
    expect(((await (await fetch(`${base}/tasks/T-1`)).json()) as Task).attachments).toBeNull();
  });
});
