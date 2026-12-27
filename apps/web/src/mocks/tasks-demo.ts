/** Rich fictional board for the actual mock-mode app only; importing this file never seeds it. */
import type { CodeLink, Task } from '@wrapt/api-client/platform';
import { generateKeyBetween } from 'fractional-indexing';
import { MOCK_USERS } from './fixtures';
import { LINKED_TASKS } from './meetings-fixtures';
import { buildMockTask, ensureMockTask, mockTasks, resetMockTasks } from './tasks';

type DemoRow = readonly [
  title: string,
  type: string,
  status: Task['status'],
  priority: Task['priority'],
  assignee: number | null,
  due?: number | null,
  parent?: number,
];
const rows: readonly DemoRow[] = [
  ['Refresh the workspace invitation flow', 'dev', 'backlog', 'medium', 0],
  ['Explain seat changes in the invitation preview', 'dev', 'todo', 'high', 0, 2, 301],
  ['Outline the autumn customer workshop', 'mkt', 'backlog', 'low', 1],
  ['Explore a guided first-run checklist', 'ab', 'backlog', 'none', null],
  ['Plan regional backup drills', 'infra', 'backlog', 'low', 2],
  ['Send the Willow Bay pilot proposal', 'sales', 'todo', 'urgent', 1, -2],
  ['Draft the workshop registration page', 'mkt', 'todo', 'high', 2, 3],
  ['Measure checklist completion by cohort', 'ab', 'todo', 'medium', 0, 5],
  ['Add a weekly review loop template', 'harness', 'todo', 'medium', null, 7],
  ['Review the workspace access glossary', 'harness', 'todo', 'none', 2],
  ['Make task imports resumable', 'dev', 'in_progress', 'high', 0, 1],
  ['Prepare Juniper Works for the pilot', 'sales', 'in_progress', 'urgent', 1, 0],
  ['Write the product tour email sequence', 'mkt', 'in_progress', 'medium', 2, 4],
  ['Compare two quickstart introductions', 'ab', 'in_progress', 'medium', 1, 8],
  ['Rotate sandbox image credentials', 'infra', 'in_progress', 'high', 0, -1],
  ['Keep command results stable while loading', 'harness', 'in_progress', 'medium', 2, 2],
  ['Show invitation expiry before sending', 'dev', 'in_progress', 'low', null, null, 301],
  ['Audit keyboard focus in task dialogs', 'dev', 'in_review', 'high', 0, 1],
  ['Proofread the customer workshop brief', 'mkt', 'in_review', 'low', 2, 3],
  ['Validate exposure event deduplication', 'ab', 'in_review', 'medium', 1],
  ['Check restore logs for the warm pool', 'infra', 'in_review', 'medium', null],
  ['Ship the notification preferences summary', 'harness', 'done', 'medium', 2],
  ['Record the Cedar Vale pilot handoff', 'sales', 'done', 'high', 1],
  ['Add invitation delivery receipts', 'dev', 'done', 'medium', 0, null, 301],
  ['Publish the workshop accessibility checklist', 'mkt', 'done', 'low', 2],
  ['Verify sandbox image checksums', 'infra', 'done', 'none', 0],
];

const KEPT_SEED_KEYS = ['T-1', 'T-2', 'T-3', 'T-4', 'T-8', 'T-9'];

/** Called once by mock boot, after the worker starts, never by browser.ts or test setup. */
export function seedDemoTasks(): void {
  const creator = MOCK_USERS[0];
  if (!creator) throw new Error('Missing demo creator');
  // The CRM's next actions point at its own tasks (T-401 and up); the demo board keeps them.
  const isCrmTask = ([key]: readonly [string, unknown]) => /^T-4\d\d$/.test(key);
  const crmTasks = [...mockTasks.items].filter(isCrmTask);
  const crmDescriptions = [...mockTasks.descriptions].filter(isCrmTask);
  resetMockTasks();
  // T-1..T-4, T-8 and T-9 of the small seed stay: the review, comments, Inbox and Meetings fixtures point at them.
  const keep = (key: string) => KEPT_SEED_KEYS.includes(key);
  // Archived, so they stay out of the board and the open count; refs, peek and GET by key still resolve them.
  const base = [...mockTasks.items]
    .filter(([key]) => keep(key))
    .map(([key, task]) => [key, { ...task, archived_at: '2026-10-01T09:00:00Z' }] as const);
  const baseDescriptions = [...mockTasks.descriptions].filter(([key]) => keep(key));
  const today = new Date();
  const date = (days: number) => {
    const at = new Date(today);
    at.setUTCDate(at.getUTCDate() + days);
    return at.toISOString().slice(0, 10);
  };
  const ranks = new Map<Task['status'], string>();
  const tasks = rows.map(([title, type, status, priority, assignee, due, parent], i) => {
    const task = buildMockTask(301 + i, title, status, type);
    task.priority = priority;
    task.assignee_id = assignee === null ? null : (MOCK_USERS[assignee]?.user.id ?? null);
    task.due_date = due == null ? null : date(due);
    task.parent = parent ? `T-${String(parent)}` : null;
    task.created_at = `${date(-7 - (i % 14))}T09:00:00Z`;
    task.description_md = `A fictional workspace improvement for the demo board.\n\nKeep the result easy to review and accessible to the whole team.\n`;
    task.rank = generateKeyBetween(ranks.get(status) ?? null, null);
    ranks.set(status, task.rank);
    return task;
  });
  mockTasks.items = new Map([
    ...base,
    ...tasks.map((task) => [task.key, task] as const),
    ...crmTasks,
  ]);
  mockTasks.relations = new Map([
    [
      '0192f3a3-0000-7000-8000-000000000301',
      {
        id: '0192f3a3-0000-7000-8000-000000000301',
        kind: 'blocks',
        from: 'T-315',
        to: 'T-311',
        created_at: today.toISOString(),
        created_by: creator.user.id,
      },
    ],
  ]);
  const stamp = '2026-10-19T09:00:00Z';
  const pull = (number: number, partial: Partial<CodeLink>): CodeLink => ({
    id: `0192f3a4-0000-7000-8000-${String(number).padStart(12, '0')}`,
    kind: 'pr',
    provider: 'github',
    repository: { id: 1000, full_name: 'acme-example/app' },
    number,
    branch: null,
    url: `https://github.com/acme-example/app/pull/${String(number)}`,
    title: null,
    state: 'open',
    closing: true,
    source: 'api',
    author: { login: 'sam-example', user: null },
    created_at: stamp,
    updated_at: stamp,
    ...partial,
  });
  // Fictional pull requests for the demo board: every state, a Related link and a lone branch.
  mockTasks.codeLinks = new Map([
    [
      'T-301',
      [
        pull(118, {
          title: 'Show seat changes in the invitation preview',
          state: 'open',
          author: {
            login: 'maya-example',
            user: { id: creator.user.id, name: creator.user.display_name },
          },
          branch: 'feature/seat-preview',
        }),
        pull(121, { title: 'Draft the invitation copy', state: 'draft', closing: false }),
        pull(109, { title: 'Add the seat helper', state: 'merged' }),
        pull(97, { title: 'Try a wider preview', state: 'closed' }),
        pull(0, {
          kind: 'branch',
          number: null,
          state: 'active',
          url: 'https://github.com/acme-example/app/tree/feature/invite-copy',
          branch: 'feature/invite-copy',
        }),
      ],
    ],
    ['T-302', [pull(130, { title: 'Show invitation expiry before sending', state: 'merged' })]],
  ]);
  mockTasks.descriptions = new Map([
    ...baseDescriptions,
    ...crmDescriptions,
    ...tasks.map(
      (task) => [task.key, new Map([[task.description_rev, task.description_md]])] as const,
    ),
  ]);
  mockTasks.subscriptions.clear();
  // The tasks the Meetings fixtures link to (T-21..T-23) stay, archived like the small seed's, so a
  // linked action item still shows its task and its status.
  for (const [number, title, status, type] of LINKED_TASKS) {
    ensureMockTask(number, title, status, type);
    const linked = mockTasks.items.get(`T-${String(number)}`);
    if (linked) linked.archived_at = '2026-10-01T09:00:00Z';
  }
  mockTasks.nextNumber = 327;
}
