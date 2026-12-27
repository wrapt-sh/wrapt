import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import type {
  FlatPage,
  GroupedPage,
  Task,
  TaskQueryRequest,
  TaskSummary,
} from '@wrapt/api-client/platform';
import { handlers } from './handlers';
import { MOCK_USERS } from './fixtures';
import { mockTasks, resetMockTasks } from './tasks';
import { recordedMockChanges, resetMockRealtime } from './realtime';
import { endMockSession, resetMockState, startMockSession } from './state';

const required = <T>(value: T | null | undefined): T => {
  if (value == null) throw new Error('Missing test fixture');
  return value;
};

const BASE = 'http://localhost:3000/api/v1';
const maya = required(MOCK_USERS[0]).user.id;
const tom = required(MOCK_USERS[1]).user.id;
let csrf = '';
const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  resetMockState();
  resetMockTasks();
  resetMockRealtime();
  csrf = startMockSession(maya).csrfToken;
});
afterEach(() => {
  endMockSession();
});

async function send(
  path: string,
  body?: unknown,
  method = 'POST',
  key = crypto.randomUUID(),
  extra: Record<string, string> = {},
) {
  return fetch(`${BASE}${path}`, {
    method,
    headers: {
      'Content-Type': 'application/json',
      'X-CSRF-Token': csrf,
      'Idempotency-Key': key,
      ...extra,
    },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
}
async function entity(path = '/tasks/T-1'): Promise<Task> {
  const response = await fetch(`${BASE}${path}`);
  expect(response.status).toBe(200);
  return response.json() as Promise<Task>;
}
async function create(body: Record<string, unknown> = {}): Promise<Task> {
  const response = await send('/tasks', { title: 'A fictional task', ...body });
  expect(response.status).toBe(201);
  return response.json() as Promise<Task>;
}
async function query(body: TaskQueryRequest = {}): Promise<FlatPage> {
  const response = await send('/tasks:query', body);
  expect(response.status).toBe(200);
  return response.json() as Promise<FlatPage>;
}
const rowKeys: (keyof TaskSummary)[] = [
  'id',
  'key',
  'title',
  'status',
  'priority',
  'visibility',
  'assignee_id',
  'type',
  'labels',
  'due_date',
  'parent',
  'rank',
  'children',
  'blocked',
  'updated_at',
  'version',
];

describe('Tasks mock wire contract (A6)', () => {
  it('supports the generated contains_none filter and negative array DSL (H1)', async () => {
    const body = { field: 'labels', op: 'contains_none', value: ['Product'] } as const;
    const page = await query({ filter: { ...body, value: [...body.value] } });
    expect(page.items.length).toBeGreaterThan(0);
    expect(page.items.some((task) => task.key === 'T-1')).toBe(false);
    const response = await fetch(`${BASE}/tasks?q=-labels:Product`);
    expect(response.status).toBe(200);
    expect(await response.json()).toEqual(page);
  });
  it('uses the generated malformed_request code for invalid JSON (H1)', async () => {
    const response = await fetch(`${BASE}/tasks`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf },
      body: '{',
    });
    expect(response.status).toBe(400);
    expect(await response.json()).toMatchObject({ code: 'malformed_request' });
  });
  it('accepts generated tasks with omitted nullable members and returns null summary fields (H1)', async () => {
    const task = required(mockTasks.items.get('T-1'));
    delete task.deleted_at;
    delete task.assignee_id;
    delete task.due_date;
    delete task.cancel_reason;
    delete task.suggestion;
    const read = await entity();
    expect(read.key).toBe('T-1');
    const page = await query({ filter: { field: 'title', op: 'eq', value: task.title } });
    expect(page.items[0]).toMatchObject({ assignee_id: null, due_date: null, parent: null });
    const grouped = await send('/tasks:query', { group_by: { field: 'assignee' } });
    const groups = (await grouped.json()) as GroupedPage;
    expect(
      groups.groups.find((group) => group.key === null)?.items.some((row) => row.key === 'T-1'),
    ).toBe(true);
    const assigned = await query({ filter: { field: 'assignee', op: 'neq', value: '@me' } });
    expect(assigned.items.some((row) => row.key === 'T-1')).toBe(false);
    const patch = await send('/tasks/T-1', { title: 'A changed fictional task' }, 'PATCH');
    expect(patch.status).toBe(200);
    const canceled = await send(
      '/tasks/T-1',
      { status: 'canceled', cancel_reason: 'wont_do' },
      'PATCH',
    );
    expect(canceled.status).toBe(200);
  });
  it('seeds every type and status, labels, a parent, blocker, restricted task and two suggestions', () => {
    const tasks = [...mockTasks.items.values()];
    expect(new Set(tasks.map((t) => t.type)).size).toBe(6);
    expect(new Set(tasks.map((t) => t.status)).size).toBe(7);
    expect(tasks.filter((t) => t.status === 'suggested')).toHaveLength(2);
    expect(tasks.some((t) => t.visibility === 'restricted')).toBe(true);
    expect(tasks.some((t) => t.parent)).toBe(true);
    expect(mockTasks.relations.size).toBeGreaterThan(0);
    const live = tasks.filter((t) => !t.deleted_at && !t.archived_at);
    expect(new Set(live.map((t) => `${t.status}:${t.rank}`)).size).toBe(live.length);
  });

  it('rejects malformed query values as invalid_query rather than returning a 500', async () => {
    for (const filter of [
      { field: 'status', op: 'eq' },
      { field: 'status', op: 'eq', value: null },
      { field: 'priority_rank', op: 'eq', value: 'high' },
      { and: [null] },
    ]) {
      const response = await send('/tasks:query', { filter });
      expect(response.status).toBe(400);
      expect(await response.json()).toMatchObject({ code: 'invalid_query' });
    }
  });

  it('refuses to replay a task body after its read access was revoked', async () => {
    const key = crypto.randomUUID();
    const body = { title: 'Access may change' };
    const response = await send('/tasks', body, 'POST', key);
    const task = (await response.json()) as Task;
    const stored = required(mockTasks.items.get(task.key));
    stored.visibility = 'restricted';
    stored.principals = [tom];
    expect((await send('/tasks', body, 'POST', key)).status).toBe(409);
  });

  it('returns exactly TaskSummary rows, full Task entities, and never 304 for viewer-scoped reads', async () => {
    const page = await query();
    expect(page.items.length).toBeGreaterThan(0);
    for (const row of page.items) expect(Object.keys(row).sort()).toEqual([...rowKeys].sort());
    const task = await entity();
    expect(task).toMatchObject({ ref: 'T-1', description_rev: 1, visibility: 'org' });
    const response = await fetch(`${BASE}/tasks/T-1`, { headers: { 'If-None-Match': '"1"' } });
    expect(response.status).toBe(200);
    expect(response.headers.get('Cache-Control')).toContain('no-store');
    expect(response.headers.get('ETag')).toBe('"1"');
  });

  it('creates and replays Idempotency-Key without another write, even after later edits', async () => {
    const body = { title: '  Ship the demo  ', labels: ['Fresh label'] };
    const key = crypto.randomUUID();
    const first = await send('/tasks', body, 'POST', key);
    const task = (await first.json()) as Task;
    expect(first.status).toBe(201);
    expect(first.headers.get('Location')).toBe(`/api/v1/tasks/${task.key}`);
    expect(task.title).toBe('Ship the demo');
    expect(task.labels[0]?.name).toBe('Fresh label');
    await send(`/tasks/${task.key}`, { title: 'Later title' }, 'PATCH');
    const count = recordedMockChanges().length;
    expect(await (await send('/tasks', body, 'POST', key)).json()).toEqual(task);
    expect(recordedMockChanges()).toHaveLength(count);
    expect((await send('/tasks', { title: 'Different' }, 'POST', key)).status).toBe(409);
  });

  it('patches custom keys with recursive RFC 7386 semantics and preserves omitted fields', async () => {
    const task = await create({ custom: { kind: 'bug', repos: ['web'], component: 'preview' } });
    const response = await send(
      `/tasks/${task.key}`,
      { custom: { kind: null, repos: ['api'] }, due_date: null },
      'PATCH',
    );
    expect(response.status).toBe(200);
    const next = (await response.json()) as Task;
    expect(next.custom).toEqual({ repos: ['api'], component: 'preview' });
    expect(next.title).toBe(task.title);
    expect(next.version).toBe(2);
    const bad = await send(`/tasks/${task.key}`, { custom: { kind: 'nonsense' } }, 'PATCH');
    expect(bad.status).toBe(422);
    expect(await bad.json()).toMatchObject({ errors: [{ pointer: '/custom/kind' }] });
  });

  it('validates title, unknown fields, parent depth, nullable fields and write preconditions', async () => {
    for (const name of ['type', 'labels', 'custom']) {
      const response = await send('/tasks', { title: 'Invalid nullable input', [name]: null });
      expect(response.status).toBe(422);
      expect(await response.json()).toMatchObject({ errors: [{ pointer: `/${name}` }] });
    }
    for (const [body, pointer] of [
      [{ title: '' }, '/title'],
      [{ title: 'x'.repeat(256) }, '/title'],
      [{ surprise: true }, '/surprise'],
      [{ title: null }, '/title'],
      [{ status: 'suggested' }, '/status'],
    ] as const) {
      const response = await send('/tasks/T-1', body, 'PATCH');
      expect(response.status).toBe(422);
      expect(await response.json()).toMatchObject({ errors: [{ pointer }] });
    }
    const parent = await create();
    const child = await create({ parent: parent.key });
    expect((await send(`/tasks/${parent.key}`, { parent: child.key }, 'PATCH')).status).toBe(422);
    const stale = await send('/tasks/T-1', { title: 'Stale' }, 'PATCH', crypto.randomUUID(), {
      'If-Match': '"999"',
    });
    expect(stale.status).toBe(412);
    expect(await stale.json()).toMatchObject({ current: { key: 'T-1', version: 1 } });
  });

  it('changing type drops unmapped custom values and replaces only an untouched template', async () => {
    const task = await create({ type: 'dev', custom: { kind: 'bug', component: 'preview' } });
    const changed = await send(
      `/tasks/${task.key}`,
      { type: 'ab', custom: { surface: 'web' } },
      'PATCH',
    );
    expect(changed.status).toBe(200);
    const next = (await changed.json()) as Task;
    expect(next.custom).toEqual({ surface: 'web' });
    expect(next.description_md).toBe(mockTasks.types.find((t) => t.key === 'ab')?.template_md);
    const written = await create({ type: 'dev', description_md: 'An authored description' });
    await send(`/tasks/${written.key}`, { type: 'ab' }, 'PATCH');
    expect((await entity(`/tasks/${written.key}`)).description_md).toBe('An authored description');
  });

  it('keeps an explicit blank description and templates an absent one', async () => {
    const blank = await create({ type: 'dev', description_md: '' });
    expect(blank.description_md).toBe('');
    const templated = await create({ type: 'dev' });
    expect(templated.description_md).toBe(
      mockTasks.types.find((t) => t.key === 'dev')?.template_md ?? '',
    );
  });

  it('ignores a null project_id and answers 422 to a value: the property was removed (PJ8d)', async () => {
    const project = '0192f3a0-0000-7000-8000-00000000e101';
    const made = await create({ title: 'Removed project', project_id: null });
    expect('project_id' in made).toBe(false);
    const patched = await send(`/tasks/${made.key}`, { project_id: null }, 'PATCH');
    expect(patched.status).toBe(200);
    expect(await patched.json()).not.toHaveProperty('project_id');
    const rejected = await send(`/tasks/${made.key}`, { project_id: project }, 'PATCH');
    expect(rejected.status).toBe(422);
    const refused = await send('/tasks', { title: 'Has a project', project_id: project });
    expect(refused.status).toBe(422);
  });

  it('no longer knows the project query field or grouping (PJ8d)', async () => {
    const titled = { field: 'title', op: 'contains', value: 'Project filter' } as const;
    expect(
      (
        await send('/tasks:query', {
          filter: { and: [titled, { field: 'project', op: 'is_null' }] },
        })
      ).status,
    ).toBe(400);
    expect(
      (await send('/tasks:query', { group_by: { field: 'project', per_group_limit: 10 } })).status,
    ).toBe(400);
    const rows = (await query({ filter: titled })).items;
    expect(rows.every((row) => !('project_id' in row))).toBe(true);
  });

  it('computes move ranks from current target neighbours and rejects anchors in other statuses', async () => {
    const a = await create({ status: 'todo' });
    const b = await create({ status: 'todo' });
    const moving = await create({ status: 'backlog' });
    const response = await send(`/tasks/${moving.key}:move`, {
      status: 'todo',
      after: b.key,
      before: a.key,
    });
    expect(response.status).toBe(200);
    const next = (await response.json()) as Task;
    expect(next.rank > b.rank && next.rank < a.rank).toBe(true);
    const foreign = await create({ status: 'in_review' });
    const bad = await send(`/tasks/${moving.key}:move`, { status: 'todo', before: foreign.key });
    expect(bad.status).toBe(422);
    expect(await bad.json()).toMatchObject({ errors: [{ pointer: '/before' }] });
    const inserted = await create({ status: 'todo' });
    const again = await send(`/tasks/${inserted.key}:move`, { after: b.key, before: a.key });
    const placed = (await again.json()) as Task;
    expect(placed.rank > b.rank && placed.rank < next.rank).toBe(true);
  });

  it('enforces workflow reasons and timestamp invariants', async () => {
    const task = await create();
    const patch = (body: unknown) => send(`/tasks/${task.key}`, body, 'PATCH');
    for (const reason of ['dismissed', 'stale', 'superseded', null]) {
      expect((await patch({ status: 'canceled', cancel_reason: reason })).status).toBe(422);
    }
    for (const reason of ['wont_do', 'duplicate', 'obsolete']) {
      expect((await patch({ status: 'canceled', cancel_reason: reason })).status).toBe(200);
    }
    const working = (await (await patch({ status: 'in_progress' })).json()) as Task;
    expect(working.started_at).not.toBeNull();
    expect(working.cancel_reason).toBeNull();
    const done = (await (await patch({ status: 'done' })).json()) as Task;
    expect(done.completed_at).not.toBeNull();
    const reopened = (await (await patch({ status: 'todo' })).json()) as Task;
    expect(reopened.completed_at).toBeNull();
    expect(reopened.started_at).toBe(working.started_at);
  });

  it.each(['dismissed', 'superseded', 'stale', 'duplicate'])(
    'dismisses a suggestion with %s, archives and restores it',
    async (reason) => {
      const task = await create({ mode: 'suggest' });
      expect((await send(`/tasks/${task.key}`, { status: 'todo' }, 'PATCH')).status).toBe(422);
      const dismissed = await send(`/tasks/${task.key}:dismiss`, { reason });
      expect(dismissed.status).toBe(200);
      expect(await dismissed.json()).toMatchObject({
        status: 'canceled',
        cancel_reason: reason,
        archived_at: expect.any(String) as unknown,
      });
      const restore = await send(`/tasks/${task.key}:restore`);
      expect(restore.status).toBe(200);
      expect(await restore.json()).toMatchObject({
        status: 'suggested',
        cancel_reason: null,
        archived_at: null,
      });
    },
  );

  it('accepts only into todo/backlog, merges duplicates, and refuses invalid or expired triage', async () => {
    const suggestion = await create({ mode: 'suggest' });
    for (const status of ['in_review', 'done', 'suggested', 'canceled'])
      expect((await send(`/tasks/${suggestion.key}:accept`, { status })).status).toBe(422);
    for (const reason of ['wont_do', 'obsolete'])
      expect((await send(`/tasks/${suggestion.key}:dismiss`, { reason })).status).toBe(422);
    expect(
      (await send(`/tasks/${suggestion.key}:dismiss`, { reason: 'dismissed', merged_into: 'T-1' }))
        .status,
    ).toBe(422);
    expect(
      (await send(`/tasks/${suggestion.key}:dismiss`, { reason: 'duplicate', merged_into: 'T-1' }))
        .status,
    ).toBe(200);
    expect(
      [...mockTasks.relations.values()].some(
        (r) => r.from === suggestion.key && r.to === 'T-1' && r.kind === 'duplicate_of',
      ),
    ).toBe(true);
    const stored = required(mockTasks.items.get(suggestion.key));
    stored.canceled_at = stored.archived_at = new Date(Date.now() - 31 * 86_400_000).toISOString();
    expect((await send(`/tasks/${suggestion.key}:restore`)).status).toBe(422);
    for (const status of ['todo', 'backlog']) {
      const fresh = await create({ mode: 'suggest' });
      expect(await (await send(`/tasks/${fresh.key}:accept`, { status })).json()).toMatchObject({
        status,
        suggestion: expect.any(Object) as unknown,
      });
      expect((await send(`/tasks/${fresh.key}:dismiss`, { reason: 'dismissed' })).status).toBe(422);
    }
  });

  it('saves description fast path and merges non-overlapping line insertions and edits', async () => {
    const task = await create({ description_md: 'one\ntwo\nthree\n' });
    const edit = (base_rev: number, markdown: string) =>
      send(`/tasks/${task.key}:editDescription`, { base_rev, markdown });
    expect((await edit(1, 'ONE\ntwo\nthree\n')).status).toBe(200);
    const merged = await edit(1, 'one\ntwo\nTHREE\n');
    expect(merged.status).toBe(200);
    expect(await merged.json()).toMatchObject({
      description_md: 'ONE\ntwo\nTHREE\n',
      description_rev: 3,
    });
    await send(`/tasks/${task.key}`, { priority: 'high' }, 'PATCH');
    expect((await edit(3, 'ONE\ntwo\nTHREE\nextra\n')).status).toBe(200);
    const other = await create({ description_md: 'a\nb\nc\n' });
    await send(`/tasks/${other.key}:editDescription`, {
      base_rev: 1,
      markdown: 'insert\na\nb\nc\n',
    });
    const insertMerge = await send(`/tasks/${other.key}:editDescription`, {
      base_rev: 1,
      markdown: 'a\nb\nC\n',
    });
    expect(await insertMerge.json()).toMatchObject({ description_md: 'insert\na\nb\nC\n' });
  });

  it('returns the complete 412 conflict body; an unknown base omits markers; retry uses current revision', async () => {
    const task = await create({ description_md: 'base\n' });
    await send(`/tasks/${task.key}:editDescription`, { base_rev: 1, markdown: 'theirs\n' });
    const conflict = await send(`/tasks/${task.key}:editDescription`, {
      base_rev: 1,
      markdown: 'mine\n',
    });
    expect(conflict.status).toBe(412);
    expect(await conflict.json()).toMatchObject({
      code: 'version_conflict',
      current: { description_rev: 2 },
      theirs: 'theirs\n',
      mine: 'mine\n',
      merged_with_markers: expect.stringContaining('<<<<<<<') as unknown,
    });
    const expired = await send(`/tasks/${task.key}:editDescription`, {
      base_rev: 0,
      markdown: 'mine\n',
    });
    expect(expired.status).toBe(412);
    expect(await expired.json()).not.toHaveProperty('merged_with_markers');
    expect(
      await (
        await send(`/tasks/${task.key}:editDescription`, { base_rev: 2, markdown: 'mine\n' })
      ).json(),
    ).toMatchObject({ description_md: 'mine\n', description_rev: 3 });
  });

  it('filters, sorts, groups and continues a group with an opaque cursor', async () => {
    const parent = await create();
    for (let i = 0; i < 4; i += 1)
      await create({
        title: `Query specimen ${String(i)}`,
        status: 'todo',
        type: 'dev',
        parent: parent.key,
        assignee_id: maya,
        due_date: '2026-10-30',
        labels: ['Query'],
        custom: { kind: 'bug', repos: ['web'] },
      });
    const filter: TaskQueryRequest['filter'] = {
      and: [
        { field: 'parent', op: 'eq', value: parent.key },
        { field: 'status_category', op: 'eq', value: 'unstarted' },
        { field: 'type', op: 'eq', value: 'dev' },
        { field: 'priority', op: 'eq', value: 'none' },
        { field: 'assignee', op: 'eq', value: '@me' },
        { field: 'due', op: 'lte', value: '2026-10-30' },
        { field: 'labels', op: 'contains_all', value: ['Query'] },
        { field: 'custom.kind', op: 'eq', value: 'bug' },
        { field: 'custom.repos', op: 'contains_any', value: ['web'] },
      ],
    };
    const first = await send('/tasks:query', {
      filter,
      text: 'specimen',
      sort: [{ field: 'title' }],
      group_by: { field: 'status', per_group_limit: 2 },
    });
    const page = (await first.json()) as GroupedPage;
    expect(page.groups).toHaveLength(1);
    expect(page.groups[0]).toMatchObject({
      key: 'todo',
      count: 4,
      items: [
        expect.objectContaining({ title: 'Query specimen 0' }),
        expect.objectContaining({ title: 'Query specimen 1' }),
      ],
    });
    const second = await send('/tasks:query', {
      filter,
      text: 'specimen',
      sort: [{ field: 'title' }],
      group_by: { field: 'status', per_group_limit: 2, group_key: 'todo' },
      cursor: required(page.groups[0]).next_cursor,
    });
    expect(await second.json()).toMatchObject({
      groups: [
        {
          key: 'todo',
          count: 4,
          next_cursor: null,
          items: [
            expect.objectContaining({ title: 'Query specimen 2' }),
            expect.objectContaining({ title: 'Query specimen 3' }),
          ],
        },
      ],
    });
    const invalid = await send('/tasks:query', {
      filter: { field: 'made_up', op: 'eq', value: 'x' },
    });
    expect(invalid.status).toBe(400);
    expect(await invalid.json()).toMatchObject({ code: 'invalid_query' });
  });

  it('supports GET DSL and flat cursor pages with Unicode search text', async () => {
    for (let i = 0; i < 3; i += 1)
      await create({ title: `Launch 🦉 ${String(i)}`, assignee_id: maya });
    const body: TaskQueryRequest = { text: '🦉', sort: [{ field: 'title' }], limit: 2 };
    const first = await query(body);
    expect(first.items).toHaveLength(2);
    const second = await query({ ...body, cursor: first.next_cursor });
    expect(second.items).toHaveLength(1);
    expect(second.next_cursor).toBeNull();
    expect(new Set([...first.items, ...second.items].map((t) => t.key)).size).toBe(3);
    const response = await fetch(
      `${BASE}/tasks?q=${encodeURIComponent('status:todo assignee:@me "Launch 🦉"')}`,
    );
    expect(response.status).toBe(200);
    expect(((await response.json()) as FlatPage).items).toHaveLength(3);
  });

  it('applies completed-window, suggested, archive, deleted defaults and explicit overrides', async () => {
    const old = await create({ status: 'done' });
    required(mockTasks.items.get(old.key)).completed_at = new Date(
      Date.now() - 40 * 86_400_000,
    ).toISOString();
    const archived = await create();
    await send(`/tasks/${archived.key}:archive`);
    const deleted = await create();
    await send(`/tasks/${deleted.key}`, undefined, 'DELETE');
    const defaults = await query({ include_total: true });
    expect(
      defaults.items.some(
        (t) => [old.key, archived.key, deleted.key].includes(t.key) || t.status === 'suggested',
      ),
    ).toBe(false);
    expect(defaults.total).toBe(defaults.items.length);
    expect(
      (await query({ filter: { field: 'status', op: 'eq', value: 'done' } })).items.some(
        (t) => t.key === old.key,
      ),
    ).toBe(true);
    expect((await query({ completed_window: 'all' })).items.some((t) => t.key === old.key)).toBe(
      true,
    );
    expect(
      (await query({ include_suggested: true })).items.filter((t) => t.status === 'suggested'),
    ).toHaveLength(2);
    expect(
      (await query({ filter: { field: 'archived_at', op: 'is_null', value: false } })).items.some(
        (t) => t.key === archived.key,
      ),
    ).toBe(true);
    expect(
      (await query({ filter: { field: 'assignee', op: 'is_null' } })).items.every(
        (t) => t.assignee_id === null,
      ),
    ).toBe(true);
  });

  it('derives readable child counts, blockers, subscriptions and parents independently of own version', async () => {
    const parent = await create();
    const child = await create({ parent: parent.key });
    await send(`/tasks/${child.key}:archive`);
    expect(await entity(`/tasks/${parent.key}`)).toMatchObject({
      version: 1,
      children: { total: 1, done: 0 },
    });
    await send(`/tasks/${child.key}`, { status: 'done' }, 'PATCH');
    expect(await entity(`/tasks/${parent.key}`)).toMatchObject({ children: { total: 1, done: 1 } });
    await send(`/tasks/${child.key}/relations`, { kind: 'blocks', target: parent.key });
    expect((await entity(`/tasks/${parent.key}`)).blocked).toBe(false);
    await send(`/tasks/${child.key}`, { status: 'todo' }, 'PATCH');
    expect((await entity(`/tasks/${parent.key}`)).blocked).toBe(true);
    expect((await send(`/tasks/${parent.key}:subscribe`)).status).toBe(204);
    expect(
      (await query({ filter: { field: 'subscribed', op: 'eq', value: true } })).items.some(
        (t) => t.key === parent.key,
      ),
    ).toBe(true);
    expect((await send(`/tasks/${parent.key}:unsubscribe`)).status).toBe(204);
    await send(`/tasks/${parent.key}`, undefined, 'DELETE');
    expect((await entity(`/tasks/${child.key}`)).parent).toBeNull();
    await send(`/tasks/${parent.key}:restore`);
    expect((await entity(`/tasks/${child.key}`)).parent).toBe(parent.key);
  });

  it('refreshes query aggregates between requests and excludes unreadable children and blockers', async () => {
    const parent = await create({ title: 'Query projection parent' });
    const child = await create({ parent: parent.key });
    await send(`/tasks/${child.key}/relations`, { kind: 'blocks', target: parent.key });
    const filter: TaskQueryRequest['filter'] = {
      and: [
        { field: 'title', op: 'eq', value: parent.title },
        { field: 'has_children', op: 'eq', value: true },
        { field: 'blocked', op: 'eq', value: true },
      ],
    };
    const visible = await query({ filter });
    expect(visible.items).toHaveLength(1);
    expect(visible.items[0]).toMatchObject({
      key: parent.key,
      children: { total: 1, done: 0 },
      blocked: true,
    });

    const stored = required(mockTasks.items.get(child.key));
    stored.visibility = 'restricted';
    stored.principals = [tom];
    expect((await query({ filter })).items).toEqual([]);
    const hidden = await query({ filter: { field: 'title', op: 'eq', value: parent.title } });
    expect(hidden.items[0]).toMatchObject({ children: { total: 0, done: 0 }, blocked: false });

    stored.visibility = 'org';
    stored.status = 'done';
    const response = await send('/tasks:query', {
      filter: { field: 'title', op: 'eq', value: parent.title },
      group_by: { field: 'status' },
    });
    expect(response.status).toBe(200);
    const grouped = (await response.json()) as GroupedPage;
    expect(grouped.groups.flatMap((group) => group.items)[0]).toMatchObject({
      children: { total: 1, done: 1 },
      blocked: false,
    });
  });

  it.each(['blocks', 'duplicate_of', 'relates_to'] as const)(
    'rejects removing %s through its target endpoint without changing either task',
    async (kind) => {
      const source = await create();
      const target = await create();
      const added = await send(`/tasks/${source.key}/relations`, { kind, target: target.key });
      expect(added.status).toBe(201);
      const relation = (await added.json()) as { id: string; from: string; to: string };
      const before = await entity(`/tasks/${relation.from}`);
      const targetBefore = await entity(`/tasks/${relation.to}`);
      const rejected = await send(
        `/tasks/${relation.to}/relations/${relation.id}`,
        undefined,
        'DELETE',
      );
      expect(rejected.status).toBe(404);
      expect(mockTasks.relations.has(relation.id)).toBe(true);
      expect(await entity(`/tasks/${relation.from}`)).toEqual(before);
      expect(await entity(`/tasks/${relation.to}`)).toEqual(targetBefore);
      expect(
        (await send(`/tasks/${relation.from}/relations/${relation.id}`, undefined, 'DELETE'))
          .status,
      ).toBe(204);
      expect(mockTasks.relations.has(relation.id)).toBe(false);
    },
  );

  it('emits entity and collection realtime frames for writes, and relations only on the from task', async () => {
    const a = await create();
    const b = await create();
    const added = await send(`/tasks/${a.key}/relations`, { kind: 'blocks', target: b.key });
    const relation = (await added.json()) as { id: string };
    expect(recordedMockChanges().at(-1)).toMatchObject({
      topics: [`entity:${a.key}`, 'collection:tasks'],
      frame: { ref: a.key, event_type: 'tasks.relation.added', op: 'updated' },
    });
    expect((await entity(`/tasks/${b.key}`)).version).toBe(1);
    expect((await fetch(`${BASE}/tasks/${b.key}/relations`)).status).toBe(200);
    await send(`/tasks/${a.key}/relations/${relation.id}`, undefined, 'DELETE');
    expect(recordedMockChanges().at(-1)).toMatchObject({
      topics: [`entity:${a.key}`, 'collection:tasks'],
      frame: { event_type: 'tasks.relation.removed' },
    });
    for (const change of recordedMockChanges())
      expect(change.topics).toEqual([`entity:${String(change.frame.ref)}`, 'collection:tasks']);
  });

  it('batchUpdate rolls back atomically, reports partial results, and replays without extra frames', async () => {
    const a = await create();
    const b = await create();
    const items = [
      { key: a.key, patch: { status: 'done' } },
      { key: b.key, patch: { title: '' } },
    ];
    expect(await (await send('/tasks:batchUpdate', { items })).json()).toMatchObject([
      { status: 409 },
      { status: 422 },
    ]);
    expect((await entity(`/tasks/${a.key}`)).status).toBe('todo');
    const key = crypto.randomUUID();
    expect(
      await (await send('/tasks:batchUpdate', { items, atomic: false }, 'POST', key)).json(),
    ).toMatchObject([{ status: 200, version: 2 }, { status: 422 }]);
    const count = recordedMockChanges().length;
    await send('/tasks:batchUpdate', { items, atomic: false }, 'POST', key);
    expect(recordedMockChanges()).toHaveLength(count);
    const c = await create();
    const d = await create();
    const committed = await send('/tasks:batchUpdate', {
      items: [c, d].map((task) => ({ key: task.key, patch: { status: 'done' } })),
    });
    expect(await committed.json()).toMatchObject([{ status: 200 }, { status: 200 }]);
    expect((await entity(`/tasks/${c.key}`)).rank).not.toBe((await entity(`/tasks/${d.key}`)).rank);
  });

  it('enforces owner visibility, creator-only delete, share rules and resolves refs from the live store', async () => {
    const task = await create();
    await send(`/tasks/${task.key}:setVisibility`, { visibility: 'restricted', principals: [] });
    expect((await entity(`/tasks/${task.key}`)).principals).toContain(maya);
    csrf = startMockSession(tom).csrfToken;
    expect((await fetch(`${BASE}/tasks/${task.key}`)).status).toBe(404);
    expect(await (await fetch(`${BASE}/refs/${task.key}`)).json()).toMatchObject({
      state: 'restricted',
      title: null,
    });
    expect((await send('/tasks/T-1', undefined, 'DELETE')).status).toBe(403);
    csrf = startMockSession(maya).csrfToken;
    await send(`/tasks/${task.key}`, { title: 'Ref follows the store' }, 'PATCH');
    expect(await (await fetch(`${BASE}/refs/${task.key}`)).json()).toMatchObject({
      title: 'Ref follows the store',
      chip_state: 'todo',
      url: `/tasks/${task.key}`,
    });
    endMockSession();
    expect((await fetch(`${BASE}/tasks/T-1`)).status).toBe(401);
  });

  it('serves all built-in views, typed catalogues, bootstrap feature, and resettable failure toggles', async () => {
    const types = (await (await fetch(`${BASE}/tasks/types`)).json()) as {
      key: string;
      fields: unknown[];
    }[];
    expect(types).toHaveLength(6);
    expect(types.find((t) => t.key === 'dev')?.fields.length).toBeGreaterThan(0);
    const views = (await (await fetch(`${BASE}/tasks/views`)).json()) as { id: string }[];
    expect(views.map((v) => v.id)).toEqual([
      'all_open',
      'my_assigned',
      'my_created',
      'my_subscribed',
      'suggested',
      'overdue',
      'due_today',
      'due_this_week',
      'blocked',
      'recently_completed',
      'canceled',
      'archived',
    ]);
    expect(await (await fetch(`${BASE}/bootstrap`)).json()).toMatchObject({
      features: expect.arrayContaining(['tasks.enabled']) as unknown,
      modules: expect.arrayContaining(['tasks']) as unknown,
    });
    mockTasks.failWrites = { status: 503, times: 1 };
    expect((await send('/tasks', { title: 'Retry' })).status).toBe(503);
    expect((await send('/tasks', { title: 'Retry' })).status).toBe(201);
    mockTasks.enabled = false;
    expect((await fetch(`${BASE}/tasks/T-1`)).status).toBe(503);
    resetMockTasks();
    expect((await fetch(`${BASE}/tasks/T-1`)).status).toBe(200);
  });
});
