/**
 * Nine sample tasks for the task view (owner request, 2026-12-20): Development, Marketing and
 * Research, each with a one-line, a medium and a full brief, the same as `mockup/task-samples.js`.
 * Research is not a task type, so those three are Development tasks of kind `spike` with the tag
 * "Research". Off by default, so the demo board keeps its size: `localStorage` key
 * `wrapt.mock.taskSamples` = `1` seeds them (`boot.ts`). Everything here is invented.
 */
import type { CodeLink, Task } from '@wrapt/api-client/platform';
import { generateKeyBetween } from 'fractional-indexing';
import { seedMockComment } from './comments';
import { mockFiles } from './file-state';
import { MOCK_USERS } from './fixtures';
import { mockLinkItem, mockLinks } from './links';
import { buildMockTask, mockTasks } from './tasks';
import { seedMockThread } from './threads';
import { Script, THREADS_BASE_TIME } from './threads-fixtures';

const person = (name: string): string => {
  const found = MOCK_USERS.find((u) => u.user.display_name === name);
  if (!found) throw new Error(`No mock person ${name}`);
  return found.user.id;
};
const MAYA = person('Maya Lind');
const TOM = person('Tom Becker');
const INES = person('Ines Moreau');
const OMAR = person('Omar Haddad');
const TOMASZ = person('Tomasz Nowak');
const PRIYA = person('Priya Rao');

const INVOICE_RETRY = `When a customer's mail server is down for a few minutes, the invoice email bounces and we never send it again. Three customers asked for the same invoice twice this month.

Send it again with a short delay, and tell the account owner if it still fails:

- try again after 5 minutes, 1 hour and 12 hours
- stop at the first success, and never send two copies
- after the third failure, add a note to the customer's timeline
`;

const METERING = `## Why

Plans are priced per seat, but our cost follows agent minutes. Two pilots use more than 40% of all minutes and pay the same as a team that runs one thread a week. Finance wants the first metered invoice for **November**, and Sales needs a price that can be explained in one sentence.

## What we build

1. Count the minutes of every thread, per workspace and per day.
2. Show the running total to admins, with the plan's allowance next to it.
3. Add one line to the invoice when a workspace goes over its allowance.

Nothing stops when a workspace goes over. We send an email at 80% and at 100%, and the work continues.

### Price

| Plan | Included minutes | Each extra minute |
|---|---|---|
| Pilot | 1,000 | not billed |
| Team | 6,000 | $0.04 |
| Business | 30,000 | $0.03 |

### The event we store

A thread writes one event when it stops, and one every hour while it runs, so a crash loses at most an hour.

\`\`\`
{ "workspace": "northwind", "thread": "TH-31",
  "from": "2026-10-20T09:00Z", "minutes": 47, "idempotency": "TH-31/3" }
\`\`\`

## Rules

- Waiting for a person does not count. Only the time an agent works does.
- A minute belongs to the day it started, in the workspace's time zone.
- An event that arrives twice is counted once, by its \`idempotency\` value.
- A correction is a new event with negative minutes. We never edit one.

## Ready when

- [x] The price is agreed with Finance
- [x] The event is written by every thread
- [ ] Totals match the thread log for two full weeks
- [ ] An admin sees today's minutes on the billing page
- [ ] The invoice line passes the Stripe test clock for a month with a plan change
- [ ] Support has a one-page answer to "why is my invoice higher?"

## Not now

Alerts per person, limits per project and prepaid packs. Write them down in [[N-2]] when a customer asks.
`;

const FIRST_EMAIL = `Half of new trials never start a thread. The first email lists eleven features and has five links, so nobody knows what to do first.

One email, one step: connect a repository and ask the agent one question about it.

- subject line that names their own repository
- one button, no feature list
- a reply goes to a person, and the email says so
`;

const CAMPAIGN = `## Goal

**40 teams of 20 to 200 people on a paid plan by December 15.** Today we close about 11 a month, and most of them asked us, not the other way round.

## Who we talk to

Operations managers who already have a reporting tool and still check every number by hand twice. They do not need to be told that reports are fast. They need a reason to trust the numbers.

> "I do not check less. I check numbers that nobody on my team can explain."
> An operations manager, sample interview, September

## What we say

1. Every report uses the same definitions your team agreed on.
2. Each number shows where it comes from.
3. You can start with one report, this afternoon.

We do not say: "10x", "autonomous", "replace".

## Channels and budget

| Channel | What | Owner | Budget |
|---|---|---|---|
| Webinar | Trust a report without checking it twice | Maya Lind | $2,000 |
| LinkedIn | Six short posts, two with video | Ines Moreau | $9,000 |
| Email | Four emails to 3,100 stalled trials | Ines Moreau | $0 |
| Blog | Two customer stories | Tom Becker | $1,200 |

## Timeline

- **Oct 27** landing page and tracking are ready
- **Nov 3** first posts and the first email
- **Nov 12** webinar
- **Nov 24** halfway check: below 15 teams we move the LinkedIn budget to the webinar replay
- **Dec 15** final count

## Checks before launch

- [x] Both customers approved their stories
- [x] Links carry the campaign name
- [ ] Consent text on the webinar form is approved
- [ ] The landing page loads under two seconds on a phone
- [ ] Sales has the one-page answer sheet

## After the launch

Post the numbers here every Monday: visits, trials started, calls booked, teams paid.
`;

const TRANSCRIPTS = `A thread that runs for a day writes about 60 MB of transcript. Opening it takes nine seconds, because we load all of it.

Compare, with the same five real-size threads:

1. Postgres rows, one per message
2. One file per thread, with an index
3. ClickHouse, next to the product events

Write down the time to open the last 200 messages, the time to search one thread, and the cost per month for 10,000 threads. Two days at most. The result is a note with a recommendation, not code.
`;

const PILOTS = `## The question

Nine of the last fourteen pilots used the product daily for two weeks, then dropped to almost nothing in week three. Five recovered. **What is different about the five?**

We will use the answer to decide whether the next quarter goes into onboarding, into the review screen, or into neither.

## What we think now

| Guess | What we would see | How we check |
|---|---|---|
| The first champion goes on holiday or changes team | One person made more than 70% of the threads | Product data |
| Setup covered one repository and nobody added a second | Repository count stays at 1 | Product data |
| Reviews got slower, not faster | Time to merge goes up in week 2 | Git data, 4 interviews |
| The trial felt finished | "We learned what we wanted" | Interviews |

## Method

1. Read the data for all 14 pilots first, so that the interviews ask about things that happened.
2. Talk to 8 people: 4 from pilots that recovered, 4 from pilots that did not. 30 minutes each.
3. Two people code the notes separately, then compare.

### Interview guide

- Tell me about the last time you opened the product. What were you trying to do?
- Who else on the team used it? What did they say about it?
- What did you do instead, the week after?
- If it disappeared tomorrow, who would notice first?

Do not ask "would you use it if it had X?".

### The query

\`\`\`
select workspace, week, count(distinct person) as people,
       count(*) as threads
from product.thread_started
where workspace in (select id from pilots_2026)
group by workspace, week
\`\`\`

## What we hand over

- [x] The list of 14 pilots with their weekly numbers
- [ ] Eight interview notes, linked here
- [ ] One page: the answer, how sure we are, and what would change our mind
- [ ] A 20-minute read-out for Product and Sales

## Limits

Fourteen pilots is a small number. We look for a pattern worth testing, not for a proof. Recordings stay in the project, and quotes are used without names.
`;

interface Sample {
  number: number;
  title: string;
  type?: string;
  status: Task['status'];
  priority?: Task['priority'];
  assignee?: string;
  by: string;
  created: string;
  updated: string;
  due?: string;
  tags?: string[];
  custom?: Record<string, unknown>;
  description?: string;
  subscribed?: boolean;
  source?: Task['source'];
}

const SAMPLES: readonly Sample[] = [
  {
    number: 501,
    title: 'Show the plan name in the billing page header',
    status: 'todo',
    by: PRIYA,
    created: '2026-10-20',
    updated: '2026-10-20T04:40',
    description: 'The header only says "Billing".\n',
  },
  {
    number: 502,
    title: 'Retry invoice emails that bounce once',
    status: 'in_progress',
    priority: 'high',
    assignee: OMAR,
    by: TOM,
    created: '2026-10-14',
    updated: '2026-10-20T06:05',
    due: '2026-10-24',
    tags: ['Bug'],
    custom: { kind: 'bug', repos: ['acme-example/billing'], component: 'invoice-mailer' },
    description: INVOICE_RETRY,
  },
  {
    number: 503,
    title: 'Usage-based billing: meter agent minutes and put them on the monthly invoice',
    status: 'in_progress',
    priority: 'urgent',
    assignee: OMAR,
    by: MAYA,
    created: '2026-10-06',
    updated: '2026-10-20T07:38',
    due: '2026-11-06',
    tags: ['Feature', 'Revenue'],
    custom: {
      kind: 'feature',
      repos: ['acme-example/billing', 'acme-example/api', 'acme-example/web'],
      component: 'metering',
    },
    description: METERING,
    subscribed: true,
    source: {
      ref: 'M-40',
      anchor: null,
      meta: null,
      excerpt:
        'We would pay for what the agents do. Just tell us the number before the invoice does.',
    },
  },
  {
    number: 504,
    title: 'Put the four cleared customer logos on the pricing page',
    type: 'mkt',
    status: 'todo',
    by: INES,
    created: '2026-10-19',
    updated: '2026-10-19T12:20',
  },
  {
    number: 505,
    title: 'Rewrite the first email of the trial',
    type: 'mkt',
    status: 'in_progress',
    priority: 'medium',
    assignee: INES,
    by: MAYA,
    created: '2026-10-12',
    updated: '2026-10-20T05:10',
    due: '2026-10-27',
    tags: ['Improvement'],
    custom: {
      channels: ['Email'],
      campaign: 'Trial onboarding',
      target_metric: 'First thread within 24 h',
    },
    description: FIRST_EMAIL,
  },
  {
    number: 506,
    title: 'Autumn campaign: move mid-size engineering teams from trial to paid',
    type: 'mkt',
    status: 'in_progress',
    priority: 'high',
    assignee: INES,
    by: INES,
    created: '2026-10-02',
    updated: '2026-10-20T07:02',
    due: '2026-11-20',
    tags: ['Campaign', 'Revenue'],
    custom: {
      channels: ['Blog', 'Email', 'LinkedIn', 'Webinar'],
      campaign: 'Autumn 2026',
      launch_date: '2026-11-03',
      target_metric: '40 paid teams by Dec 15',
    },
    description: CAMPAIGN,
    subscribed: true,
  },
  {
    number: 507,
    title: 'Can an agent read live captions from Google Meet?',
    status: 'backlog',
    by: TOMASZ,
    created: '2026-10-18',
    updated: '2026-10-18T08:30',
    tags: ['Research'],
    custom: { kind: 'spike' },
  },
  {
    number: 508,
    title: 'Compare three ways to store long agent transcripts',
    status: 'todo',
    priority: 'medium',
    assignee: TOMASZ,
    by: OMAR,
    created: '2026-10-15',
    updated: '2026-10-19T13:45',
    due: '2026-10-30',
    tags: ['Research'],
    custom: { kind: 'spike', component: 'threads' },
    description: TRANSCRIPTS,
  },
  {
    number: 509,
    title: 'Why do pilots go quiet after the third week? Interviews and a read of the data',
    status: 'in_progress',
    priority: 'high',
    assignee: PRIYA,
    by: MAYA,
    created: '2026-10-01',
    updated: '2026-10-20T07:21',
    due: '2026-11-13',
    tags: ['Research'],
    custom: { kind: 'spike', component: 'onboarding' },
    description: PILOTS,
    subscribed: true,
    source: {
      ref: 'M-48',
      anchor: null,
      meta: null,
      excerpt: 'Let us ask the ones who came back what made them come back.',
    },
  },
];

/** The sub-tasks: number, title, status, assignee, parent. */
const SUB_TASKS: readonly (readonly [number, string, Task['status'], string | null, number])[] = [
  [511, 'Find every place that sends an invoice email', 'done', OMAR, 502],
  [512, 'Queue with three delays and one key per invoice', 'in_progress', OMAR, 502],
  [513, 'Note on the customer timeline after the third failure', 'todo', null, 502],
  [514, 'Write a usage event when a thread stops', 'done', TOMASZ, 503],
  [515, 'Write a usage event every hour while a thread runs', 'done', TOMASZ, 503],
  [516, 'Daily totals per workspace, in its own time zone', 'done', OMAR, 503],
  [517, 'Compare two weeks of totals with the thread log', 'in_progress', OMAR, 503],
  [518, 'Minutes and allowance on the billing page', 'in_progress', PRIYA, 503],
  [519, 'Invoice line and proration for a plan change', 'todo', OMAR, 503],
  [520, 'Emails at 80% and 100% of the allowance', 'todo', INES, 503],
  [521, 'Support page: why is my invoice higher?', 'backlog', null, 503],
  [522, 'Three subject lines to choose from', 'done', INES, 505],
  [523, 'Send the draft to five people who started a trial this month', 'todo', INES, 505],
  [524, 'Landing page with one form', 'in_progress', PRIYA, 506],
  [525, 'Two customer stories, approved by the customers', 'done', TOM, 506],
  [526, 'Four emails to stalled trials', 'in_progress', INES, 506],
  [527, 'Six LinkedIn posts', 'todo', INES, 506],
  [528, 'Webinar outline and a dry run', 'todo', MAYA, 506],
  [529, 'Answer sheet for Sales', 'todo', TOM, 506],
  [530, 'Weekly numbers for all 14 pilots', 'done', TOMASZ, 509],
  [531, 'Invite eight people to an interview', 'done', PRIYA, 509],
  [532, 'Interviews with four pilots that recovered', 'in_progress', PRIYA, 509],
  [533, 'Interviews with four pilots that did not', 'todo', PRIYA, 509],
  [534, 'One page with the answer', 'todo', MAYA, 509],
];

const RELATIONS: readonly (readonly ['blocks' | 'relates_to', string, string])[] = [
  ['relates_to', 'T-502', 'T-503'],
  ['blocks', 'T-503', 'T-307'],
  ['blocks', 'T-315', 'T-503'],
  ['blocks', 'T-307', 'T-506'],
  ['relates_to', 'T-505', 'T-506'],
  ['relates_to', 'T-508', 'T-509'],
  ['blocks', 'T-509', 'T-506'],
];

/** The threads: number, title, agent, status, owner, task, started (UTC). */
const THREADS: readonly (readonly [
  number,
  string,
  'claude' | 'codex',
  'running' | 'idle' | 'done',
  string,
  string,
  string,
])[] = [
  [
    30,
    'Where do we know that a thread works, and when does it only wait?',
    'claude',
    'done',
    OMAR,
    'T-503',
    '2026-10-08T10:10',
  ],
  [
    31,
    'Invoice emails: retry queue and its tests',
    'claude',
    'running',
    OMAR,
    'T-502',
    '2026-10-20T07:32',
  ],
  [
    32,
    'Daily totals: write the query and test daylight saving',
    'codex',
    'done',
    OMAR,
    'T-503',
    '2026-10-16T15:40',
  ],
  [
    33,
    'Compare two weeks of totals with the thread log',
    'claude',
    'idle',
    OMAR,
    'T-503',
    '2026-10-20T05:50',
  ],
  [
    34,
    'Billing page: minutes used and what is left',
    'claude',
    'running',
    PRIYA,
    'T-503',
    '2026-10-20T07:28',
  ],
  [
    35,
    'Check that every campaign link carries the campaign name',
    'codex',
    'done',
    INES,
    'T-506',
    '2026-10-19T09:15',
  ],
  [
    36,
    'Draft the four emails from the two customer stories',
    'claude',
    'running',
    INES,
    'T-506',
    '2026-10-20T06:50',
  ],
  [
    37,
    'Weekly threads and people for the 14 pilots',
    'claude',
    'done',
    TOMASZ,
    'T-509',
    '2026-10-12T14:00',
  ],
  [
    38,
    'Group the first three interview notes by theme',
    'claude',
    'idle',
    PRIYA,
    'T-509',
    '2026-10-20T06:05',
  ],
];

/** Pages that attach or mention a sample, newest first. */
const LINKED: readonly (readonly [task: string, ref: string, kind: string, title: string])[] = [
  ['T-503', 'N-2', 'mentions', 'Roadmap'],
  ['T-503', 'C-12', 'attached', 'Northwind Traders'],
  ['T-505', 'N-7', 'attached', 'Beta feedback summary'],
  ['T-506', 'N-4', 'attached', 'Pricing page copy'],
  ['T-506', 'N-2', 'mentions', 'Roadmap'],
  ['T-508', 'N-14', 'mentions', 'How thread VMs work'],
  ['T-509', 'N-7', 'attached', 'Beta feedback summary'],
  ['T-509', 'C-12', 'attached', 'Northwind Traders'],
];

const COMMENTS: readonly (readonly [task: string, by: string, at: string, text: string])[] = [
  [
    'T-502',
    TOM,
    '2026-10-16T09:20',
    'Northwind asked again today. Please tell me when it is live, then I write to them.',
  ],
  [
    'T-503',
    MAYA,
    '2026-10-12T11:05',
    'Finance agreed to the table above. The Pilot plan stays unbilled until January.',
  ],
  [
    'T-503',
    OMAR,
    '2026-10-17T14:30',
    'Totals for week 41 match the log. Week 42 is off by 63 minutes, all from two threads that crossed midnight. [[TH-33]] looks at it.',
  ],
  [
    'T-503',
    PRIYA,
    '2026-10-20T07:10',
    'The sketch for the billing page is attached. The allowance is a line, not a gauge, so a number over 100% still reads well.',
  ],
  [
    'T-505',
    MAYA,
    '2026-10-15T08:45',
    'Keep the reply-to a real person. Half of the useful answers last quarter came from replies.',
  ],
  [
    'T-506',
    TOM,
    '2026-10-14T10:00',
    'Both stories are approved. Larkspur asked us to leave out their team size.',
  ],
  ['T-506', INES, '2026-10-19T10:40', 'Three links had no campaign name; [[TH-35]] fixed them.'],
  [
    'T-506',
    MAYA,
    '2026-10-20T06:15',
    'I can do the webinar on Nov 12, but not the week after. Dry run on the 10th?',
  ],
  [
    'T-509',
    TOMASZ,
    '2026-10-13T15:20',
    'The weekly numbers are in the file. Five pilots recovered, and four of them added a second repository in week 2.',
  ],
  [
    'T-509',
    PRIYA,
    '2026-10-20T07:20',
    'Three interviews done. Two people said the same thing without being asked: nobody owned the reports after setup.',
  ],
];

const FILES: readonly (readonly [
  task: string,
  name: string,
  type: string,
  size: number,
  by: string,
])[] = [
  ['T-503', 'price-table-v4.csv', 'text/csv', 38_912, MAYA],
  ['T-503', 'billing-page-sketch.pdf', 'application/pdf', 421_888, PRIYA],
  ['T-506', 'autumn-brief.pdf', 'application/pdf', 1_258_291, INES],
  ['T-506', 'story-northwind.md', 'text/markdown', 88_064, TOM],
  ['T-506', 'story-larkspur.md', 'text/markdown', 93_184, TOM],
  ['T-509', 'pilots-weekly.csv', 'text/csv', 9216, TOMASZ],
  ['T-509', 'interview-guide.pdf', 'application/pdf', 65_536, PRIYA],
];

const pull = (number: number, title: string, state: 'open' | 'merged'): CodeLink => ({
  id: `0192f3a4-0000-7000-8000-${String(number).padStart(12, '0')}`,
  kind: 'pr',
  provider: 'github',
  repository: { id: 1001, full_name: 'acme-example/billing' },
  number,
  branch: null,
  url: `https://github.com/acme-example/billing/pull/${String(number)}`,
  title,
  state,
  closing: true,
  source: 'api',
  author: { login: 'omar-example', user: { id: OMAR, name: 'Omar Haddad' } },
  created_at: '2026-10-16T09:00:00Z',
  updated_at: '2026-10-19T09:00:00Z',
});

const padded = (n: number) => String(n).padStart(12, '0');

/** Called by mock boot after `seedDemoTasks()`; some relations point at that board's tasks. */
export function seedTaskSamples(): void {
  const labels = new Map(mockTasks.labels.map((label) => [label.name, label]));
  const label = (name: string) => {
    let found = labels.get(name);
    if (!found) {
      found = {
        id: `0192f3a2-0000-7000-8000-${padded(500 + labels.size)}`,
        name,
        color: 'var(--s1)',
        created_at: '2026-10-01T09:00:00Z',
        created_by: MAYA,
        archived_at: null,
      };
      labels.set(name, found);
      mockTasks.labels.push(found);
    }
    return { id: found.id, name: found.name, color: found.color };
  };
  const ranks = new Map<Task['status'], string>();
  const add = (task: Task) => {
    // After the demo board's cards, whose ranks are in the "a" range.
    task.rank = generateKeyBetween(ranks.get(task.status) ?? 'b00', null);
    ranks.set(task.status, task.rank);
    mockTasks.items.set(task.key, task);
    mockTasks.descriptions.set(task.key, new Map([[task.description_rev, task.description_md]]));
  };
  for (const sample of SAMPLES) {
    const task = buildMockTask(sample.number, sample.title, sample.status, sample.type ?? 'dev');
    task.priority = sample.priority ?? 'none';
    task.assignee_id = sample.assignee ?? null;
    task.created_by = { user_id: sample.by, via: { type: 'user', user_id: sample.by } };
    task.created_at = `${sample.created}T09:00:00Z`;
    task.updated_at = `${sample.updated}:00Z`;
    task.due_date = sample.due ?? null;
    task.labels = (sample.tags ?? []).map(label);
    task.custom = sample.custom ?? {};
    task.description_md = sample.description ?? '';
    task.source = sample.source ?? null;
    add(task);
    if (sample.subscribed) mockTasks.subscriptions.set(task.key, new Set([MAYA]));
  }
  let rank: string | null = 'c000';
  for (const [number, title, status, assignee, parent] of SUB_TASKS) {
    const above = SAMPLES.find((sample) => sample.number === parent);
    const task = buildMockTask(number, title, status, above?.type ?? 'dev');
    task.parent = `T-${String(parent)}`;
    task.assignee_id = assignee;
    task.description_md = '';
    add(task);
    // One order for all of them, whatever their status: the order a person gave them.
    task.rank = rank = generateKeyBetween(rank, null);
  }
  mockTasks.nextNumber = Math.max(mockTasks.nextNumber, 535);
  RELATIONS.forEach(([kind, from, to], index) => {
    const id = `0192f3a3-0000-7000-8000-${padded(500 + index)}`;
    mockTasks.relations.set(id, {
      id,
      kind,
      from,
      to,
      created_at: '2026-10-16T09:00:00Z',
      created_by: MAYA,
    });
  });
  mockTasks.codeLinks.set('T-502', [
    pull(2311, 'Retry a bounced invoice email three times', 'open'),
  ]);
  mockTasks.codeLinks.set('T-503', [
    pull(2307, 'Billing page: minutes used and what is left', 'open'),
    pull(2301, 'Write one usage event an hour while a thread runs', 'merged'),
  ]);
  for (const [number, title, agent, status, owner, task, started] of THREADS) {
    const at = `${started}:00Z`;
    const createdMin = (THREADS_BASE_TIME - Date.parse(at)) / 60_000;
    const about = mockTasks.items.get(task);
    seedMockThread({
      number,
      title,
      goal: title,
      agent,
      model: agent === 'claude' ? 'claude-opus-5-5' : 'gpt-6-astra',
      owner,
      status,
      ...(status === 'idle' ? { waiting_reason: 'reply' as const } : {}),
      createdMin,
      ...(status === 'done' ? { endedMin: createdMin - 45 } : {}),
      task: { ref: task, title: about?.title ?? task, chip_state: about?.status ?? 'todo' },
      size: '4x16',
      repos: [['acme-app', 'main']],
      autonomy: 'autonomous',
      driver: 'none',
      script: new Script()
        .user(`Work on [[${task}]].`, owner, 0)
        .startTurn(owner)
        .agent(`I read ${task} and what it links to. I start with: ${title}.`, 'sample-1'),
    });
  }
  for (const [task, ref, kind, title] of LINKED) {
    const item = mockLinkItem(ref, kind);
    item.other.title = title;
    mockLinks.incoming.set(task, [...(mockLinks.incoming.get(task) ?? []), item]);
  }
  for (const [task, by, at, text] of COMMENTS)
    seedMockComment(task, { author_user_id: by, created_at: `${at}:00Z`, body_md: text });
  FILES.forEach(([task, filename, content_type, size_bytes, by], index) => {
    const id = `0198f0c0-2500-7000-8000-${padded(index + 1)}`;
    mockFiles.items.set(id, {
      id,
      owner_ref: task,
      purpose: 'attachment',
      filename,
      content_type,
      size_bytes,
      sha256: null,
      status: 'ready',
      legal_hold: false,
      created_at: '2026-10-18T09:00:00Z',
      created_by: by,
      agent_ref: null,
      content_url: `/api/v1/files/${id}/content`,
    });
    mockFiles.content.set(id, new TextEncoder().encode(`Fictional ${filename}\n`));
  });
}
