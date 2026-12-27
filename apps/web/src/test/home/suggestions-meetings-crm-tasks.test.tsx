/**
 * The headless suggestion sources of Meetings, CRM and Tasks (plan E9, HL4; PRD-00 SHL-FR-143):
 * each reads its own module's data over the mocks, reports the cards its rule proposes and throws
 * when its data cannot be read. Home's ranking, dismissals and cards are tested in `shell/home/`.
 * The clock is the mocks' "now": Tuesday 2026-10-20, 10:00 in Berlin. Fictional data only.
 */
import { waitFor } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { problem } from '@/mocks/http';
import { mockCrm, resetMockCrm, seedMockHomeDayCrm } from '@/mocks/crm';
import { mockMeetings, resetMockMeetings, seedMockHomeDayMeetings } from '@/mocks/meetings';
import { buildMockTask, mockTasks, resetMockTasks } from '@/mocks/tasks';
import type { Suggestion } from '@/shell/sdk';
import { renderSource, server, setupSourceWorld, sourceOf, TODAY } from './source-harness';

const MAYA = MOCK_USERS[0]?.user.id ?? '';
const TOM = MOCK_USERS[1]?.user.id ?? '';

// The mocks build their fixtures from `Date.now()`: freeze it before the harness resets them.
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-10-20T10:00:00+02:00'));
});
afterEach(() => {
  vi.useRealTimers();
});
setupSourceWorld();
beforeEach(() => {
  resetMockMeetings();
  resetMockCrm();
  resetMockTasks();
  seedMockHomeDayMeetings();
  seedMockHomeDayCrm();
});

type Run = Awaited<ReturnType<typeof renderSource<Suggestion>>>;

async function reported(run: Run): Promise<readonly Suggestion[]> {
  await waitFor(() => {
    expect(run.last()).toBeDefined();
  });
  return run.last() ?? [];
}

describe('Meetings: today’s open action items become a card per meeting', () => {
  const source = () => sourceOf('meetings', 'homeSuggestions');

  it('reports one card for the meeting with Maya’s suggested items, with every field', async () => {
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    const cards = await reported(run);
    expect(cards).toEqual([
      {
        id: 'M-48',
        module: 'meetings',
        ref: 'M-48',
        reason: '',
        title: 'Turn the 2 open action items of Weekly planning into tasks',
        short: 'Turn Weekly planning’s 2 action items into tasks',
        verb: 'Start a thread',
        rank: 3,
        prefill: {
          mode: 'thread',
          text: 'Turn the action items of [[M-48]] into tasks, with owners and due dates.',
          pills: [{ ref: 'M-48', title: 'Weekly planning' }],
        },
      },
    ]);
    // Reported once for the list, not on every render.
    expect(run.reports).toHaveLength(1);
  });

  it('asks for the person’s suggested items of the local day, and the project when there is one', async () => {
    const seen: URLSearchParams[] = [];
    server.use(
      http.get('/api/v1/meetings/action-items', ({ request }) => {
        seen.push(new URL(request.url).searchParams);
        return HttpResponse.json({ items: [], next_cursor: null });
      }),
    );
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    expect(await reported(run)).toEqual([]);
    const query = seen[0];
    expect(query?.get('state')).toBe('suggested');
    expect(query?.get('owner')).toBe('me');
    expect(query?.get('from')).toBe(TODAY.today);
    expect(query?.get('to')).toBe(TODAY.today);
  });

  it('uses the singular for one item, and shows another person only their own items', async () => {
    // Tom owns one suggested item of today's meeting; Maya's two are not his.
    const run = await renderSource<Suggestion>(source(), { user: 1 });
    const cards = await reported(run);
    expect(cards.map((c) => c.title)).toEqual([
      'Turn the open action item of Weekly planning into a task',
    ]);
  });

  it('groups the rows by meeting: one card each, in the order the rows come', async () => {
    const row = (meeting: string, title: string, id: string) => ({
      id,
      meeting,
      meeting_title: title,
      meeting_at: '2026-10-20T07:00:00Z',
      state: 'suggested',
      text: 'Follow up',
    });
    server.use(
      http.get('/api/v1/meetings/action-items', () =>
        HttpResponse.json({
          items: [
            row('M-50', 'Design review', 'a'),
            row('M-48', 'Weekly planning', 'b'),
            row('M-50', 'Design review', 'c'),
            row('M-50', 'Design review', 'd'),
          ],
          next_cursor: null,
        }),
      ),
    );
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    const cards = await reported(run);
    expect(cards.map((c) => [c.ref, c.title])).toEqual([
      ['M-50', 'Turn the 3 open action items of Design review into tasks'],
      ['M-48', 'Turn the open action item of Weekly planning into a task'],
    ]);
  });

  it('reports nothing when the items are no longer suggested', async () => {
    const record = mockMeetings.records.get('M-48');
    for (const item of record?.detail.action_items ?? []) item.state = 'accepted';
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    expect(await reported(run)).toEqual([]);
  });

  it('reports nothing on a day without a meeting of hers, and follows the clock', async () => {
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    await waitFor(() => {
      expect(run.last()?.map((c) => c.ref)).toEqual(['M-48']);
    });
    run.rerender({ today: '2026-10-21' });
    await waitFor(() => {
      expect(run.last()).toEqual([]);
    });
  });

  it('throws when the items cannot be read', async () => {
    server.use(http.get('/api/v1/meetings/action-items', () => problem(500, 'internal_error')));
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    await waitFor(() => {
      expect(run.failed()).toBe(true);
    });
    expect(run.reports).toEqual([]);
  });
});

describe('the HL4 day seeds', () => {
  it('add Maya\u2019s items once, and the reset drops them', () => {
    const items = () => mockMeetings.records.get('M-48')?.detail.action_items.length ?? 0;
    const before = items();
    seedMockHomeDayMeetings();
    expect(items()).toBe(before);
    resetMockMeetings();
    expect(items()).toBe(before - 2);
  });
});

describe('CRM: an open deal with a follow-up due today or overdue', () => {
  const source = () => sourceOf('crm', 'homeSuggestions');
  const deal = (company: string) => {
    const found = mockCrm.deals.find(
      (d) => mockCrm.companies.find((c) => c.key === d.company)?.name === company,
    );
    if (!found) throw new Error(`no deal of ${company}`);
    return found;
  };

  it('reports Maya’s deal whose follow-up is due today, with every field', async () => {
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    const cards = await reported(run);
    const quill = deal('Quillstack');
    expect(cards).toEqual([
      {
        id: quill.key,
        module: 'crm',
        ref: quill.key,
        reason: 'due today',
        title: 'Prepare the next step for Quillstack',
        short: 'Prepare Quillstack’s follow-up',
        verb: 'Prepare the follow-up',
        rank: 1,
        prefill: {
          mode: 'thread',
          text: `Prepare the next step on [[${quill.key}]]: [[${quill.next_action?.task_key ?? ''}]].`,
          pills: [{ ref: quill.key, title: 'Quillstack' }],
        },
      },
    ]);
    expect(run.reports).toHaveLength(1);
  });

  it('says overdue for a follow-up before today', async () => {
    const quill = deal('Quillstack');
    if (quill.next_action) quill.next_action.due = '2026-10-18';
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    const cards = await reported(run);
    expect(cards.map((c) => [c.ref, c.reason])).toEqual([[quill.key, 'overdue']]);
  });

  it('asks with an explicit date, not a relative word', async () => {
    const seen: string[] = [];
    server.use(
      http.get('/api/v1/deals', ({ request }) => {
        seen.push(new URL(request.url).searchParams.get('q') ?? '');
        return HttpResponse.json({ items: [], next_cursor: null });
      }),
    );
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    expect(await reported(run)).toEqual([]);
    const q = seen[0] ?? '';
    expect(q).toContain('owner:@me');
    expect(q).toContain('status:open');
    expect(q).toContain('next_action_kind:follow_up');
    expect(q).toContain('next_action_due<=2026-10-20');
  });

  it('leaves out a meeting next action and a later follow-up', async () => {
    // Larkspur Bank (Maya) has a meeting today; Quillstack is moved to a later day.
    const quill = deal('Quillstack');
    if (quill.next_action) quill.next_action.due = '2026-10-22';
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    expect(await reported(run)).toEqual([]);
  });

  it('shows another person only their own deals', async () => {
    // Brightline Health is Tom's, overdue since 2026-10-19; Maya's deals are not his.
    const run = await renderSource<Suggestion>(source(), { user: 1 });
    const cards = await reported(run);
    expect(cards.map((c) => [c.title, c.reason])).toEqual([
      ['Prepare the next step for Brightline Health', 'overdue'],
    ]);
  });

  it('leaves out a won or lost deal', async () => {
    const quill = deal('Quillstack');
    quill.status = 'won';
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    expect(await reported(run)).toEqual([]);
  });

  it('throws when the deals cannot be read', async () => {
    server.use(http.get('/api/v1/deals', () => problem(500, 'internal_error')));
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    await waitFor(() => {
      expect(run.failed()).toBe(true);
    });
    expect(run.reports).toEqual([]);
  });
});

describe('Tasks: an open task due today or overdue with no open thread of the person', () => {
  const source = () => sourceOf('tasks', 'homeSuggestions');

  function addTask(
    number: number,
    title: string,
    options: {
      assignee?: string | null;
      due?: string | null;
      status?: 'todo' | 'done' | 'canceled';
    },
  ) {
    const task = buildMockTask(number, title, options.status ?? 'todo');
    task.assignee_id = options.assignee === undefined ? MAYA : options.assignee;
    task.due_date = options.due === undefined ? '2026-10-20' : options.due;
    mockTasks.items.set(task.key, task);
    return task;
  }
  /** The threads reading: `open` threads of the owner, each on a task. */
  function openThreads(rows: { owner: string; task: string | null }[]) {
    const seen: URLSearchParams[] = [];
    server.use(
      http.get('/api/v1/threads', ({ request }) => {
        const params = new URL(request.url).searchParams;
        seen.push(params);
        const items = rows
          .filter((r) => params.get('owner') === null || params.get('owner') === r.owner)
          .map((r) => ({
            owner_id: r.owner,
            status: 'running',
            task: r.task === null ? null : { ref: r.task, state: 'active', title: 'Any' },
          }));
        return HttpResponse.json({ items, next_cursor: null });
      }),
    );
    return seen;
  }

  beforeEach(() => {
    // The small seed holds no due dates of Maya's; start from none of hers so each test adds its own.
    for (const [key, task] of mockTasks.items)
      if (task.assignee_id === MAYA) mockTasks.items.delete(key);
  });

  it('reports the task due today, with every field', async () => {
    addTask(901, 'Send the pilot summary', {});
    openThreads([]);
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    expect(await reported(run)).toEqual([
      {
        id: 'T-901',
        module: 'tasks',
        ref: 'T-901',
        reason: 'due today',
        title: 'Start a thread on Send the pilot summary',
        short: 'Start on T-901',
        verb: 'Start a thread',
        rank: 0,
        prefill: {
          mode: 'thread',
          text: '',
          pills: [{ ref: 'T-901', title: 'Send the pilot summary' }],
        },
      },
    ]);
    expect(run.reports).toHaveLength(1);
  });

  it('says overdue for a due date before today', async () => {
    addTask(902, 'Rotate the sandbox credentials', { due: '2026-10-17' });
    openThreads([]);
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    const cards = await reported(run);
    expect(cards.map((c) => [c.ref, c.reason])).toEqual([['T-902', 'overdue']]);
  });

  it('leaves out another person’s task, a later one, one without a date and a closed one', async () => {
    addTask(903, 'Tom’s task', { assignee: TOM });
    addTask(904, 'Later task', { due: '2026-10-21' });
    addTask(905, 'Undated task', { due: null });
    addTask(906, 'Finished task', { status: 'done' });
    addTask(907, 'Dropped task', { status: 'canceled' });
    addTask(908, 'The one', {});
    openThreads([]);
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    expect((await reported(run)).map((c) => c.ref)).toEqual(['T-908']);
  });

  it('leaves out a task with an open thread of hers, but not one with another person’s thread', async () => {
    addTask(910, 'Has her thread', {});
    addTask(911, 'Has Tom’s thread', {});
    addTask(912, 'Has no thread', {});
    const seen = openThreads([
      { owner: MAYA, task: 'T-910' },
      { owner: TOM, task: 'T-911' },
      { owner: MAYA, task: null },
    ]);
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    expect((await reported(run)).map((c) => c.ref)).toEqual(['T-911', 'T-912']);
    expect(seen[0]?.get('group')).toBe('open');
    expect(seen[0]?.get('owner')).toBe(MAYA);
  });

  it('suggests a task whose thread has finished', async () => {
    addTask(913, 'Its thread finished', {});
    // The server answers only open threads for `group=open`: a finished one is not in the list.
    openThreads([]);
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    expect((await reported(run)).map((c) => c.ref)).toEqual(['T-913']);
  });

  it('works over the default mocks: the thread list honours group and owner', async () => {
    addTask(914, 'Over the shared mocks', {});
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    expect((await reported(run)).map((c) => c.ref)).toEqual(['T-914']);
  });

  it('throws when the tasks cannot be read', async () => {
    openThreads([]);
    server.use(http.post('/api/v1/tasks\\:query', () => problem(500, 'internal_error')));
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    await waitFor(() => {
      expect(run.failed()).toBe(true);
    });
    expect(run.reports).toEqual([]);
  });

  it('throws when the threads cannot be read, rather than suggest a task that has a thread', async () => {
    addTask(915, 'Would be suggested', {});
    server.use(http.get('/api/v1/threads', () => problem(500, 'internal_error')));
    const run = await renderSource<Suggestion>(source(), { user: 0 });
    await waitFor(() => {
      expect(run.failed()).toBe(true);
    });
    expect(run.reports).toEqual([]);
  });
});
