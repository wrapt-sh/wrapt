import type { DiffDoc, Proposal, ProposalAction, ProposalState } from '@/shell/review/api';
import { formatRef, parseRef } from '@wrapt/api-client/refs';
import { delay, http, HttpResponse, type HttpHandler } from 'msw';
import { MOCK_USERS } from './fixtures';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  etag,
  expectedVersion,
  idempotencyStore,
  jsonBody,
  listParams,
  object,
  pageLimit,
  problem,
  roleOf,
} from './http';
import { mockInbox, raiseMockItem, resolveMockItem } from './inbox';
import { loopProposals } from './loops';
import { applyProposedEdit, mockNotes, revertProposedEdit } from './notes';
import { recordMockEmailSent } from './crm';
import { mockHasGmailSend } from './integrations';
import { mockMail } from './mail';
import { commitChange, emitNotify } from './realtime';
import { createMockTask, mockTasks, updateTask } from './tasks';
import { currentMockSession } from './state';

const NOW = Date.parse('2026-10-24T09:00:00Z');
const MAYA = required(MOCK_USERS[0]).user.id,
  TOM = required(MOCK_USERS[1]).user.id;
const states: ProposalState[] = [
  'pending',
  'approved',
  'applied',
  'failed',
  'rejected',
  'expired',
  'withdrawn',
  'auto_applied',
  'reverted',
];
const reasons = ['wrong', 'low_quality', 'not_needed', 'duplicate', 'other'] as const;
const replay = idempotencyStore();
const userActor = (user_id: string): Proposal['proposer'] => ({ type: 'user', user_id });
const uuid = (n: number) => `0198f0c0-3000-7000-8000-${String(n).padStart(12, '0')}`;
const agentActor = (ref: string, grant: number): Proposal['proposer'] => ({
  type: 'agent',
  user_id: MAYA,
  agent: { kind: 'thread', ref, grant_id: uuid(grant), provider: 'claude_code' },
});

interface Payload {
  fields: Record<string, unknown>;
  edits: Record<string, unknown> | null;
  inverse: Record<string, unknown> | null;
}
interface HeldOperation {
  action: 'apply' | 'retry' | 'revert';
  userId: string;
  note: string | null;
}
const payloads = new Map<string, Payload>();
const held = new Map<string, HeldOperation>();

export const mockReview = {
  items: new Map<string, Proposal>(),
  /** Markdown isn't a task field, but shares its authoritative version. */
  longText: new Map<string, string>(),
  failNextApply: false,
  holdOps: false,
  /** Answer the next approval with `409 proposal_stale`, whatever the target's version. */
  staleNext: false,
  /** Answer reverts of a Notes edit with `409 revert_conflict` and the conflicting blocks. */
  revertConflict: false,
  /** Detail reads of these keys fail with the status. */
  failDetail: new Map<string, number>(),
  /** Holds every detail read until it settles (a test-controlled gate). */
  holdDetail: undefined as Promise<void> | undefined,
  delayMs: 0,
  requests: [] as {
    method: string;
    path: string;
    query: URLSearchParams;
    body: unknown;
    ifMatch: string | null;
    idempotencyKey: string | null;
  }[],
};

// The Loops mock reads the proposals of its runs' outputs from here.
loopProposals.lookup = (ref) => mockReview.items.get(ref);

function patch(ref: string, field: 'title' | 'status', after: string): DiffDoc {
  // `dev:mock` replaces the Tasks fixtures with its demo board after these defaults are built; a
  // proposal about a task that is not there simply starts with an empty before value.
  const task = mockTasks.items.get(ref);
  return {
    class: 'entity_patch',
    rows: [
      {
        field,
        label: field === 'title' ? 'Title' : 'Status',
        value_type: field === 'title' ? 'text' : 'enum',
        before: task?.[field] ?? '',
        after,
      },
    ],
  };
}
function build(n: number, changes: Partial<Proposal> = {}): Proposal {
  const key = `PC-${String(n)}`,
    at = new Date(NOW - n * 60_000).toISOString();
  return {
    id: uuid(n),
    key,
    ref: key,
    version: 1,
    class: 'entity_patch',
    kind: 'tasks.edit',
    state: 'pending',
    target_ref: 'T-1',
    base_version: mockTasks.items.get('T-1')?.version ?? 1,
    created_by: MAYA,
    proposer: userActor(MAYA),
    reviewers: [MAYA],
    source_ref: 'user',
    test: false,
    redacted: false,
    rationale_md: 'Update this task after checking the source.',
    sources: [],
    confidence: null,
    policy_outcome: null,
    decided_by: null,
    decision: null,
    applied: null,
    error: null,
    stale_at: null,
    op: null,
    created_at: at,
    updated_at: at,
    expires_at: new Date(NOW + 7 * 86400_000).toISOString(),
    diff: patch('T-1', 'title', 'A clearer task title'),
    transitions: [],
    ...changes,
  };
}
const descriptionBefore =
  '# Task guide\n\nOpen a task to explore its details.\n\nUse the peek drawer to keep your place in the list.';
const descriptionAfter =
  '# A clearer task guide\n\nOpen a task to explore its details and history.\n\nUse the peek drawer to keep your place, then edit the title when you are ready.';

function fieldsOf(diff: Proposal['diff']): Record<string, unknown> {
  switch (diff?.class) {
    case 'entity_patch':
      return Object.fromEntries(diff.rows.map((row) => [row.field, row.after]));
    case 'long_text':
      return { [diff.field]: diff.after_md };
    case 'entity_create':
      return Object.fromEntries(
        diff.fields.map((field) => [field.label.toLowerCase(), field.value]),
      );
    default:
      return {};
  }
}

/**
 * Rebuild proposals against the current tasks and raise their Inbox items (`review.request`,
 * and `review.apply_failed` for `PC-4`); reset tasks and Inbox first for a fresh world.
 */
export function resetMockReview(): void {
  resetReviewState();
  seedReviewInbox();
}

/** A new proposal and review request arriving while Maya has the queue open. */
export function addMockPendingProposal(): Proposal {
  const number = Math.max(...[...mockReview.items.keys()].map((key) => Number(key.slice(3)))) + 1;
  const at = new Date().toISOString();
  const p = build(number, {
    created_at: at,
    updated_at: at,
    rationale_md: 'A newly arrived task title to review.',
  });
  mockReview.items.set(p.key, p);
  payloads.set(p.key, { fields: fieldsOf(p.diff), edits: null, inverse: null });
  raiseMockItem(MAYA, {
    type_id: 'review.request',
    class: 'review_request',
    severity: 'warn',
    lifecycle: 'condition',
    done_allowed: false,
    source_ref: p.key,
    subject_ref: p.target_ref ?? null,
    primary_action: 'review',
    title: `Review ${p.key}`,
    body_md: '',
    dedupe_key: `review:${p.key}`,
    actor_user_id: MAYA,
  });
  notice(p, 'submitted');
  return p;
}

/**
 * The proposals alone. Loading this module never touches another mock's state: the worker can
 * load it after a test has already seeded the Inbox (the browser journeys start it lazily).
 */
function resetReviewState(): void {
  replay.clear();
  payloads.clear();
  held.clear();
  mockReview.items.clear();
  mockReview.longText = new Map([['T-2', descriptionBefore]]);
  mockReview.failNextApply = false;
  mockReview.holdOps = false;
  mockReview.staleNext = false;
  mockReview.revertConflict = false;
  mockReview.failDetail = new Map();
  mockReview.holdDetail = undefined;
  mockReview.delayMs = 0;
  mockReview.requests = [];
  const t2 = required(mockTasks.items.get('T-2')),
    t3 = required(mockTasks.items.get('T-3'));
  // Relative to the real clock: the revert window is 30 days, and a fixed date would expire it.
  const at = new Date(Date.now() - 86400_000).toISOString();
  const decision: NonNullable<Proposal['decision']> = {
    by: userActor(MAYA),
    at: new Date(NOW - 2 * 60_000).toISOString(),
    edited: false,
    note: null,
    reason_code: null,
    detail_code: null,
    rebased_from: null,
  };
  const sources: NonNullable<Proposal['sources']> = [
    { label: 'Acme company profile', url: 'https://www.acme.example/about' },
    {
      label: 'Acme funding announcement',
      url: 'https://news.example/acme-raises',
      quote: 'Acme has introduced a new product for small teams.',
    },
  ];
  const fixtures = [
    build(1, {
      proposer: {
        type: 'agent',
        user_id: MAYA,
        agent: { kind: 'thread', ref: 'TH-7', grant_id: uuid(100), provider: 'claude_code' },
      },
      source_ref: 'TH-7',
      reviewers: [MAYA, TOM],
      confidence: 0.82,
      rationale_md:
        '## Clarify the task title\n\nThe company profile and announcement agree. See [[T-1]].',
      sources,
      policy_outcome: {
        mode: 'direct_above',
        guards: [
          { name: 'only_empty_fields', passed: false },
          { name: 'min_sources', passed: true },
        ],
        outcome: 'proposed',
        min_confidence: 0.8,
      },
      diff: {
        class: 'entity_patch',
        rows: [
          {
            field: 'title',
            label: 'Title',
            value_type: 'text',
            before: required(mockTasks.items.get('T-1')).title,
            after: 'Acme launch task',
            source: { label: 'Acme company profile', url: 'https://www.acme.example/about' },
            confidence: 0.82,
          },
        ],
      },
    }),
    build(2, {
      class: 'long_text',
      kind: 'tasks.describe',
      target_ref: 'T-2',
      base_version: t2.version,
      reviewers: [MAYA, TOM],
      source_ref: 'TH-8',
      proposer: agentActor('TH-8', 101),
      diff: {
        class: 'long_text',
        field: 'description',
        before_md: descriptionBefore,
        after_md: descriptionAfter,
      },
    }),
    build(3, {
      class: 'entity_create',
      kind: 'tasks.create',
      target_ref: null,
      base_version: null,
      source_ref: 'TH-7',
      proposer: agentActor('TH-7', 100),
      rationale_md: 'Create a task for the launch checklist.',
      diff: {
        class: 'entity_create',
        entity_kind: 'task',
        fields: [
          { label: 'Title', value: 'Launch checklist', value_type: 'text' },
          { label: 'Status', value: 'todo', value_type: 'enum' },
        ],
      },
    }),
    build(4, {
      state: 'failed',
      target_ref: 'T-2',
      base_version: t2.version,
      decided_by: 'user',
      decision: { ...decision },
      error: { code: 'apply_unknown', message: 'The worker stopped before confirming the change.' },
      diff: patch('T-2', 'title', 'A reviewed task title'),
    }),
    build(5, {
      state: 'applied',
      target_ref: 'T-3',
      base_version: t3.version,
      decided_by: 'user',
      decision: { ...decision, at },
      created_at: new Date(NOW - 86400_000 - 5 * 60_000).toISOString(),
      updated_at: at,
      applied: { at, version: t3.version },
      diff: {
        class: 'entity_patch',
        rows: [
          {
            field: 'title',
            label: 'Title',
            value_type: 'text',
            before: 'Earlier task title',
            after: t3.title,
          },
        ],
      },
    }),
    build(6, {
      test: true,
      source_ref: 'TH-9',
      proposer: agentActor('TH-9', 102),
      rationale_md: 'A recorded test run; never apply this change.',
    }),
    build(7, {
      state: 'rejected',
      decided_by: 'user',
      decision: {
        ...decision,
        reason_code: 'not_needed',
        note: 'The existing title already says this.',
      },
    }),
    build(8, {
      class: 'outbound_action',
      kind: 'tasks.post',
      target_ref: 'T-3',
      base_version: t3.version,
      reviewers: [MAYA, TOM],
      diff: {
        class: 'outbound_action',
        channel: 'linkedin',
        text: 'Meet the Acme launch. Learn more at https://www.acme.example/about',
        limit: 3000,
        recipients: ['Acme company page'],
      },
    }),
    build(9, {
      state: 'auto_applied',
      target_ref: 'T-3',
      base_version: t3.version,
      decided_by: 'policy',
      applied: { at, version: t3.version },
      created_at: new Date(NOW - 86400_000 - 9 * 60_000).toISOString(),
      updated_at: at,
      policy_outcome: {
        mode: 'direct_above',
        guards: [
          { name: 'only_empty_fields', passed: true },
          { name: 'min_sources', passed: true },
        ],
        outcome: 'apply_direct',
        min_confidence: 0.8,
      },
      diff: {
        class: 'entity_patch',
        rows: [
          {
            field: 'status',
            label: 'Status',
            value_type: 'enum',
            before: 'done',
            after: t3.status,
          },
        ],
      },
    }),
    build(10, {
      state: 'failed',
      op: 'retry',
      target_ref: 'T-2',
      base_version: t2.version,
      decided_by: 'user',
      decision: { ...decision },
      error: { code: 'apply_unknown', message: 'Retry is still running.' },
      diff: patch('T-2', 'status', 'done'),
    }),
    build(11, { reviewers: [TOM], diff: patch('T-1', 'status', 'done') }),
  ];
  for (const p of fixtures) {
    mockReview.items.set(p.key, p);
    let inverse: Record<string, unknown> | null = null;
    if (p.applied && p.diff?.class === 'entity_patch')
      inverse = Object.fromEntries(p.diff.rows.map((r) => [r.field, r.before]));
    payloads.set(p.key, { fields: fieldsOf(p.diff), edits: null, inverse });
  }
  held.set('PC-10', { action: 'retry', userId: MAYA, note: null });
}

/**
 * The Notes fixtures (WK2b): `PC-12`, a pending `notes.edit` on `N-4`, and `PC-13`, the applied one
 * that the Notes mock's agent edit names. Opt-in, so the queue's own fixtures stay `PC-1`..`PC-11`;
 * no Inbox item is raised. Idempotent.
 */
export function seedMockNoteProposals(): void {
  if (mockReview.items.has('PC-12')) return;
  const at = new Date(Date.now() - 3600_000).toISOString();
  const base = mockNotes.notes.get('N-4')?.version ?? 1;
  const fixtures = [
    build(12, {
      class: 'long_text',
      kind: 'notes.edit',
      target_ref: 'N-4',
      base_version: base,
      source_ref: 'TH-2',
      proposer: agentActor('TH-2', 112),
      confidence: 0.82,
      rationale_md:
        'The open questions say the trial stays at **14 days**; Tom confirmed it in M-41.',
      diff: {
        class: 'long_text',
        field: 'body',
        before_md: '- [x] Keep the free trial at 14 days',
        after_md: '- [x] Keep the free trial at 14 days (confirmed by Tom)',
      },
    }),
    build(13, {
      class: 'long_text',
      kind: 'notes.edit',
      state: 'applied',
      version: 3,
      target_ref: 'N-4',
      base_version: base,
      source_ref: 'TH-2',
      proposer: agentActor('TH-2', 113),
      rationale_md: 'The Team plan also has audit history.',
      decided_by: 'user',
      decision: {
        by: userActor(MAYA),
        at,
        edited: false,
        note: null,
        reason_code: null,
        detail_code: null,
        rebased_from: null,
      },
      applied: { at, version: base },
      updated_at: at,
      diff: {
        class: 'long_text',
        field: 'body',
        before_md: '- **Team**: adds review queues.',
        after_md: '- **Team**: adds review queues and audit history.',
      },
    }),
  ];
  for (const p of fixtures) {
    mockReview.items.set(p.key, p);
    payloads.set(p.key, { fields: fieldsOf(p.diff), edits: null, inverse: null });
  }
}

const loopRunActor = (ref: string, grant: number): Proposal['proposer'] => ({
  type: 'agent',
  user_id: TOM,
  agent: { kind: 'loop_run', ref, grant_id: uuid(grant), provider: 'harness' },
});

/**
 * The Loops fixtures (AG7b): `PC-14` to `PC-16`, L-1's three field proposals (C-kestrel Seats,
 * C-tessellate Industry and Use cases), and `PC-17`, `PC-18`, L-4's two post drafts.
 * Their `source_ref` is the run that proposed them, as the server's is. Opt-in and idempotent; the
 * reviewers are the loop's owner and Maya.
 */
export function seedMockLoopProposals(): void {
  if (mockReview.items.has('PC-14')) return;
  const row = (
    field: string,
    label: string,
    before: string,
    after: string,
    confidence: number,
    quote: string,
  ) => ({
    field,
    label,
    value_type: 'text' as const,
    before,
    after,
    confidence,
    source: { label: quote, quote: null, ref: null, url: null },
  });
  const patch = (n: number, target: string, run: string, r: ReturnType<typeof row>): Proposal =>
    build(n, {
      class: 'entity_patch',
      kind: 'loops.field_update',
      target_ref: target,
      base_version: 1,
      source_ref: run,
      proposer: loopRunActor(run, 140 + n),
      reviewers: [TOM, MAYA],
      confidence: r.confidence,
      rationale_md: 'Found while enriching the company; each value cites its source.',
      diff: { class: 'entity_patch', rows: [r] },
    });
  const post = (n: number, channel: string, text: string, ref: string): Proposal =>
    build(n, {
      class: 'outbound_action',
      kind: 'loops.post_draft',
      target_ref: null,
      base_version: null,
      source_ref: 'L-4/run-3',
      proposer: loopRunActor('L-4/run-3', 140 + n),
      reviewers: [TOM, MAYA],
      rationale_md: `Draft for ${channel}, about [[${ref}]].`,
      diff: { class: 'outbound_action', channel, text, limit: channel === 'X' ? 280 : 3000 },
    });
  const fixtures = [
    patch(
      14,
      'C-kestrel',
      'L-1/run-14',
      row('seats', 'Seats', '60', '85', 0.64, 'LinkedIn: 85 people list sales roles'),
    ),
    patch(
      15,
      'C-tessellate',
      'L-1/run-12',
      row(
        'industry',
        'Industry',
        'Software',
        'Software, Healthcare',
        0.72,
        'Their site names two hospital customers',
      ),
    ),
    patch(
      16,
      'C-tessellate',
      'L-1/run-12',
      row(
        'use_cases',
        'Use cases',
        'Operations, Support',
        'Operations, Support, Sales',
        0.7,
        'Job post: "Head of sales" for a new team',
      ),
    ),
    post(
      17,
      'LinkedIn',
      'Report generation is now about three times faster. We read the files in parallel per directory, so a large repo goes from 6m 40s to 2m 10s.\n\nIt also moved activation: teams who see their reports sooner start their first import sooner.\n\nChangelog: changelog.example',
      'T-197',
    ),
    post(
      18,
      'X',
      'Quality Check comments now list the failing tests, closest to your diff first, instead of just a count. A pilot customer asked for it on a Friday call; it ships this week.',
      'T-205',
    ),
  ];
  for (const p of fixtures) {
    mockReview.items.set(p.key, p);
    payloads.set(p.key, { fields: fieldsOf(p.diff), edits: null, inverse: null });
  }
}

/**
 * The CRM fixtures (CC4b P5): `PC-19`, a pending `crm.field` on C-1 (the drawer's "1 to review"),
 * `PC-20`, a pending `crm.deal_close` of D-6, and `PC-21`, a pending `crm.create` of a company.
 * Their `source_ref` is the run that proposed them. Opt-in and idempotent; the reviewers are
 * Maya and Tom. Raises the review requests of the pending ones.
 */
export function seedMockCrmProposals(): void {
  if (mockReview.items.has('PC-19')) return;
  const run = (n: number) => loopRunActor('L-1/run-14', 160 + n);
  const fixtures = [
    build(19, {
      class: 'entity_patch',
      kind: 'crm.field',
      target_ref: 'C-1',
      base_version: 1,
      source_ref: 'L-1/run-14',
      proposer: run(19),
      reviewers: [MAYA, TOM],
      confidence: 0.64,
      rationale_md: 'The careers page lists sales roles; the headcount looks higher.',
      sources: [
        {
          label: 'LinkedIn: 85 people list sales roles',
          url: 'https://www.linkedin.example/company/kestrel-robotics',
          quote: '85 sales and account staff',
        },
      ],
      diff: {
        class: 'entity_patch',
        rows: [
          {
            field: 'custom.seats',
            label: 'Seats',
            value_type: 'number',
            before: 60,
            after: 85,
            confidence: 0.64,
            source: {
              label: 'LinkedIn: 85 people list sales roles',
              url: 'https://www.linkedin.example/company/kestrel-robotics',
              quote: '85 sales and account staff',
            },
          },
          {
            field: 'custom.industry',
            label: 'Industry',
            value_type: 'list',
            before: ['Software'],
            after: ['Software', 'Logistics'],
            confidence: 0.7,
            source: { label: 'Job post: "Warehouse automation lead"', quote: null },
          },
        ],
      },
    }),
    build(20, {
      class: 'entity_patch',
      kind: 'crm.deal_close',
      target_ref: 'D-6',
      base_version: 1,
      source_ref: 'TH-7',
      proposer: agentActor('TH-7', 161),
      reviewers: [MAYA, TOM],
      rationale_md: 'No reply to three follow-ups; the contact said the budget is frozen.',
      diff: {
        class: 'entity_patch',
        rows: [
          { field: 'status', label: 'Status', value_type: 'enum', before: 'open', after: 'lost' },
          {
            field: 'lost_reason',
            label: 'Lost reason',
            value_type: 'text',
            before: null,
            after: 'No budget this year',
          },
        ],
      },
    }),
    build(21, {
      class: 'entity_create',
      kind: 'crm.create',
      target_ref: null,
      base_version: null,
      source_ref: 'L-1/run-14',
      proposer: run(21),
      reviewers: [MAYA, TOM],
      rationale_md: 'Met on M-44; the domain is not in the CRM yet.',
      diff: {
        class: 'entity_create',
        entity_kind: 'company',
        fields: [
          { label: 'Name', value: 'Cobalt Works', value_type: 'text' },
          { label: 'Website', value: 'cobaltworks.example', value_type: 'text' },
          { label: 'Domains', value: ['cobaltworks.example'], value_type: 'list' },
          { label: 'Deal stage', value: 'inbound', value_type: 'enum' },
        ],
      },
    }),
  ];
  for (const p of fixtures) {
    mockReview.items.set(p.key, p);
    payloads.set(p.key, { fields: fieldsOf(p.diff), edits: null, inverse: null });
  }
  seedReviewInbox();
}

/**
 * A pending `product.event_definition` or `web.event_definition` (DT6b I1/I5/W, PA-FR-12) as the backend's `render_diff`
 * produces it: an `entity_create` of an "event definition" with namespace, event, source,
 * description and the declared properties. Opt-in and idempotent.
 */
export function seedMockEventProposal(
  n = 30,
  kind: 'product.event_definition' | 'web.event_definition' = 'product.event_definition',
): void {
  if (mockReview.items.has(`PC-${String(n)}`)) return;
  const p = build(n, {
    class: 'entity_create',
    kind,
    target_ref: null,
    base_version: null,
    source_ref: 'TH-9',
    proposer: agentActor('TH-9', 170),
    reviewers: [MAYA, TOM],
    rationale_md: 'The invite flow ships in T-210; nothing tracks it yet.',
    diff: {
      class: 'entity_create',
      entity_kind: 'event definition',
      fields: [
        { label: 'Namespace', value: 'acme', value_type: 'text' },
        { label: 'Event', value: 'invite_sent', value_type: 'text' },
        { label: 'Source', value: 'app', value_type: 'text' },
        { label: 'Description', value: 'A member invited a colleague.', value_type: 'text' },
        {
          label: 'Properties',
          value: ['channel: string (required)', 'seats: number'],
          value_type: 'list',
        },
      ],
    },
  });
  mockReview.items.set(p.key, p);
  payloads.set(p.key, { fields: fieldsOf(p.diff), edits: null, inverse: null });
  seedReviewInbox();
}

/**
 * A pending `crm.merge` (CC6 D11/D24) of C-2 into C-1, as the backend's diff renders it: a status
 * row, the survivor, and one row per field the agent chose (the side holding the value is the
 * `after` key). Separate from `seedMockCrmProposals` so the counts of the other CRM tests hold.
 */
export function seedMockCrmMergeProposal(keep: 'survivor' | 'loser' = 'survivor', n = 22): void {
  if (mockReview.items.has(`PC-${String(n)}`)) return;
  // D-1 hangs on C-1 (the survivor) in Inbound and D-2 on C-2 in Demo; both are open in one pipeline.
  const dealRow = {
    field: 'deal in sales',
    label: 'deal in sales',
    value_type: 'text' as const,
    before: keep === 'survivor' ? { ref: 'D-2', stage: 'Demo' } : { ref: 'D-1', stage: 'Inbound' },
    after: keep === 'survivor' ? { ref: 'D-1', stage: 'Inbound' } : { ref: 'D-2', stage: 'Demo' },
  };
  const p = build(n, {
    class: 'entity_patch',
    kind: 'crm.merge',
    target_ref: 'C-2',
    base_version: 1,
    source_ref: 'TH-7',
    proposer: agentActor('TH-7', 162),
    reviewers: [MAYA, TOM],
    rationale_md: 'Same company under a new name: both rows share the product accounts.',
    diff: {
      class: 'entity_patch',
      rows: [
        { field: 'status', label: 'status', value_type: 'enum', before: 'active', after: 'merged' },
        {
          field: 'merged into',
          label: 'merged into',
          value_type: 'text',
          before: null,
          after: 'C-1',
        },
        { field: 'source', label: 'source', value_type: 'text', before: 'C-1', after: 'C-2' },
        {
          field: 'custom.seats',
          label: 'custom seats',
          value_type: 'number',
          before: 'C-2',
          after: 'C-1',
        },
        dealRow,
      ],
    },
  });
  mockReview.items.set(p.key, p);
  payloads.set(p.key, { fields: fieldsOf(p.diff), edits: null, inverse: null });
}

/**
 * A further pending loop proposal `PC-n` (test control, AG7b): a field change by default, from the
 * run in `changes.source_ref`. Pair it with `announceMockLoopProposal` to give the run an output.
 */
export function addMockLoopProposal(n: number, changes: Partial<Proposal> = {}): Proposal {
  const p = build(n, {
    class: 'entity_patch',
    kind: 'loops.field_update',
    target_ref: 'C-kestrel',
    base_version: 1,
    source_ref: 'L-1/run-14',
    proposer: loopRunActor(changes.source_ref ?? 'L-1/run-14', 140 + n),
    reviewers: [TOM, MAYA],
    ...changes,
  });
  mockReview.items.set(p.key, p);
  payloads.set(p.key, { fields: fieldsOf(p.diff), edits: null, inverse: null });
  return p;
}

/** A fresh review world with the Notes fixtures and without Inbox items (the Notes tests). */
export function resetMockNoteProposals(): void {
  resetReviewState();
  seedMockNoteProposals();
}

/**
 * A new pending `notes.edit` on `target`, announced on the page as SV8b does (`review.proposal.submitted`
 * on `entity:N-n`). Test control.
 */
export function submitMockNoteProposal(
  target: string,
  diff: { before_md: string; after_md: string },
  changes: Partial<Proposal> = {},
): Proposal {
  const number = Math.max(...[...mockReview.items.keys()].map((key) => Number(key.slice(3)))) + 1;
  const p = build(number, {
    class: 'long_text',
    kind: 'notes.edit',
    target_ref: target,
    base_version: mockNotes.notes.get(target)?.version ?? 1,
    source_ref: 'TH-2',
    proposer: agentActor('TH-2', 200 + number),
    diff: { class: 'long_text', field: 'body', ...diff },
    ...changes,
  });
  mockReview.items.set(p.key, p);
  payloads.set(p.key, { fields: fieldsOf(p.diff), edits: null, inverse: null });
  notice(p, 'submitted');
  return p;
}

const RAVI = 'Ravi Menon <ravi.menon@commitnotes.example>';
const MAIL_BODY =
  'Hi Ravi,\n\nTwo weeks have passed since your review of Acme went live, and the readers it brought are still signing up: **22 signups** through your link so far.\n\nCould we find 20 minutes this week? I would like to hear what you would change first, and show you the export you asked for.\n\nBest,\nTom';

/**
 * The email fixtures (ML2): `PC-48`, a pending `outreach.send` that Loop L-9 drafted on behalf of
 * Tom for Maya, the approver, to send from her Gmail, and `PC-49`, one that already failed with an
 * unknown outcome (Gmail may have accepted it: no Retry). Opt-in and idempotent; no Inbox item.
 * Approving `PC-48` needs the approver's Google connection to hold `gmail.send` (else `409
 * mail_not_enabled` and it stays pending), as `mocks/mail.ts` does for a hand-written send.
 */
export function seedMockMailProposals(): void {
  if (mockReview.items.has('PC-48')) return;
  const sender = { name: 'Maya Lind', address: 'maya@wrapt.example' };
  const email = (n: number, changes: Partial<Proposal>): Proposal =>
    build(n, {
      class: 'outbound_action',
      kind: 'outreach.send',
      target_ref: null,
      base_version: null,
      source_ref: 'L-9/run-14',
      proposer: loopRunActor('L-9/run-14', 150 + n),
      reviewers: [MAYA],
      created_by: TOM,
      rationale_md: 'Two weeks after the partner review went live; the draft follows up.',
      ...changes,
      diff: {
        class: 'outbound_action',
        channel: 'email',
        text: MAIL_BODY,
        recipients: [RAVI],
        cc: [],
        subject: 'Two weeks after your Commit Notes review',
        sender,
      },
    });
  const decided = {
    by: userActor(MAYA),
    at: new Date(NOW - 60_000).toISOString(),
    edited: false,
    note: null,
    reason_code: null,
    detail_code: null,
    rebased_from: null,
  } satisfies NonNullable<Proposal['decision']>;
  const fixtures = [
    email(48, {}),
    email(49, {
      state: 'failed',
      decided_by: 'user',
      decision: decided,
      error: {
        code: 'outcome_unknown',
        message: 'Gmail did not answer; the message may have been sent.',
      },
    }),
  ];
  for (const p of fixtures) {
    mockReview.items.set(p.key, p);
    const d = p.diff?.class === 'outbound_action' ? p.diff : undefined;
    payloads.set(p.key, {
      fields: { to: d?.recipients, cc: d?.cc, subject: d?.subject, text: d?.text },
      edits: null,
      inverse: null,
    });
  }
}

/** The address of a `Name <address>` or plain recipient. */
const addressOf = (recipient: string): string => /<([^>]+)>\s*$/.exec(recipient)?.[1] ?? recipient;

/** Idempotent seed: preserve the rest of the Inbox and the original PC-1 seed. */
function seedReviewInbox(): void {
  for (const [user, items] of mockInbox.items) {
    for (const [id, item] of items) {
      if (!item.source_ref?.startsWith('PC-')) continue;
      if (item.type_id === 'review.apply_failed') {
        items.delete(id);
      } else if (item.type_id === 'review.request') {
        const p = mockReview.items.get(item.source_ref);
        if (
          !p ||
          p.state !== 'pending' ||
          p.test ||
          p.decided_by === 'policy' ||
          !p.reviewers.includes(user)
        ) {
          items.delete(id);
          continue;
        }
        Object.assign(item, {
          state: 'open',
          snoozed_until: null,
          seen_at: null,
          resolved_reason: null,
          title: `Review ${p.key}`,
          subject_ref: p.target_ref ?? null,
          dedupe_key: `review:${p.key}`,
          lifecycle: 'condition',
          done_allowed: false,
        });
      }
    }
  }
  for (const p of mockReview.items.values()) {
    if (p.state !== 'pending' || p.test || p.decided_by === 'policy') continue;
    for (const reviewer of p.reviewers) {
      if (
        [...(mockInbox.items.get(reviewer)?.values() ?? [])].some(
          (i) => i.type_id === 'review.request' && i.source_ref === p.key,
        )
      )
        continue;
      raiseMockItem(reviewer, {
        type_id: 'review.request',
        class: 'review_request',
        severity: 'warn',
        lifecycle: 'condition',
        done_allowed: false,
        source_ref: p.key,
        subject_ref: p.target_ref ?? null,
        primary_action: 'review',
        title: `Review ${p.key}`,
        body_md: '',
        dedupe_key: `review:${p.key}`,
        actor_kind: p.proposer.type,
        actor_user_id: p.created_by,
        created_at: p.created_at,
        updated_at: p.updated_at,
      });
    }
  }
  const p = required(mockReview.items.get('PC-4'));
  if (
    ![...(mockInbox.items.get(MAYA)?.values() ?? [])].some(
      (i) => i.type_id === 'review.apply_failed' && i.source_ref === p.key,
    )
  )
    raiseFailed(p, MAYA);
}
function resolveRequests(p: Proposal, notify = true): void {
  for (const [user, items] of mockInbox.items) {
    let changed = false;
    for (const item of items.values()) {
      if (
        item.type_id !== 'review.request' ||
        item.dedupe_key !== `review:${p.key}` ||
        !['open', 'snoozed'].includes(item.state)
      )
        continue;
      resolveMockItem(item, 'The proposal was decided');
      changed = true;
    }
    if (changed && notify && currentMockSession()?.userId === user)
      emitNotify('user:me', { kind: 'inbox.item.resolved' });
  }
}
function raiseFailed(p: Proposal, userId: string): void {
  if (p.test) return;
  raiseMockItem(userId, {
    type_id: 'review.apply_failed',
    class: 'alert',
    severity: 'bad',
    lifecycle: 'event',
    done_allowed: true,
    source_ref: p.key,
    subject_ref: p.target_ref ?? null,
    primary_action: 'review',
    title: `${p.key} could not be applied`,
    body_md: '',
    actor_kind: 'user',
    actor_user_id: userId,
  });
}
/** Kinds of modules whose entities this mock does not serve: Loops and the CRM (its own mock). */
const isLoopKind = (p: Proposal): boolean =>
  p.kind.startsWith('loops.') || p.kind.startsWith('crm.');
function notice(p: Proposal, suffix: string = p.op ?? p.state): void {
  // A proposal on a Notes page also announces itself on the page (SV8b): no version.
  if (isNote(p) && p.target_ref != null)
    commitChange([`entity:${p.target_ref}`], {
      ref: p.target_ref,
      event_type: `review.proposal.${suffix}`,
      op: 'updated',
    });
  const user = currentMockSession()?.userId;
  if (!p.test && user && (p.reviewers.includes(user) || p.created_by === user))
    emitNotify('user:me', { kind: `review.proposal.${suffix}` });
}
function bump(p: Proposal): void {
  p.version++;
  p.updated_at = new Date().toISOString();
}
function transition(
  p: Proposal,
  to: ProposalState,
  userId: string,
  note: string | null = null,
  notify = true,
): void {
  const from = p.state;
  p.state = to;
  bump(p);
  p.transitions ??= [];
  p.transitions.push({
    seq: p.transitions.length + 1,
    from,
    to,
    actor: userActor(userId),
    at: p.updated_at,
    note,
  });
  if (notify) notice(p, to);
}
/** A `notes.edit` proposal: its diff is a fragment of a page body, applied to the Notes mock. */
const isNote = (p: Proposal): boolean => p.kind === 'notes.edit';
/** The email proposal (ADR-0110): approving it sends from the approver's Gmail. */
const isOutreach = (p: Proposal): boolean => p.kind === 'outreach.send';
/** `s` with the first `from` replaced by `to`; the whole text when `from` is not in it. */
const swap = (text: string, from: string, to: string): string =>
  text.includes(from) ? text.replace(from, to) : to;
const NOTE_CONFLICTS = {
  conflicts: [
    { block_id: 'blk0000001', markdown: 'Someone changed this paragraph after the edit.' },
  ],
};

function target(p: Proposal): { version: number; fields: Record<string, unknown> } | undefined {
  // A loop's proposal targets an entity of a module the mock does not serve (CRM, ...).
  if (isLoopKind(p)) {
    // A post or a text with no versioned target cannot go stale.
    if (p.base_version == null) return undefined;
    return {
      version: p.base_version ?? 1,
      fields:
        p.diff?.class === 'entity_patch'
          ? Object.fromEntries(p.diff.rows.map((row) => [row.field, row.before]))
          : {},
    };
  }
  if (isNote(p)) {
    const note = mockNotes.notes.get(p.target_ref ?? '');
    return note ? { version: note.version, fields: { body: note.markdown } } : undefined;
  }
  const ref = p.target_ref ?? p.applied?.created_ref;
  const task = ref ? mockTasks.items.get(ref) : undefined;
  if (!task) return undefined;
  const payload = required(payloads.get(p.key));
  return {
    version: task.version,
    fields: Object.fromEntries(
      Object.keys(payload.fields).map((field) => [
        field,
        field === 'description'
          ? (mockReview.longText.get(task.key) ?? '')
          : (task as unknown as Record<string, unknown>)[field],
      ]),
    ),
  };
}

/** Another writer changes the version without changing a visible field. */
export function moveTarget(ref: string): void {
  updateTask(ref, {});
}

function patchTarget(ref: string, fields: Record<string, unknown>): number {
  if (typeof fields.description === 'string') mockReview.longText.set(ref, fields.description);
  return updateTask(ref, {
    ...(typeof fields.title === 'string' ? { title: fields.title } : {}),
    ...(fields.status === 'todo' || fields.status === 'done' ? { status: fields.status } : {}),
  }).version;
}
function effectiveDiff(
  p: Proposal,
  current: Record<string, unknown>,
  effective: Record<string, unknown>,
  edits: Record<string, unknown>,
): void {
  if (p.diff?.class === 'entity_patch') {
    p.diff.rows = p.diff.rows.map((row) => ({
      ...row,
      before: current[row.field],
      after: effective[row.field],
      ...(Object.hasOwn(edits, row.field)
        ? { edited: true, proposed: required(payloads.get(p.key)).fields[row.field] }
        : {}),
    }));
  } else if (p.diff?.class === 'long_text') {
    p.diff = {
      ...p.diff,
      before_md: textValue(current[p.diff.field]),
      after_md: textValue(effective[p.diff.field]),
      ...(Object.hasOwn(edits, p.diff.field)
        ? { proposed_md: textValue(required(payloads.get(p.key)).fields[p.diff.field]) }
        : {}),
    };
  }
}

function textValue(value: unknown): string {
  return typeof value === 'string' ? value : '';
}

function finish(
  p: Proposal,
  op: HeldOperation,
  options: { failure?: boolean; notify?: boolean; settled?: boolean; code?: string } = {},
): void {
  const notify = options.notify !== false;
  const payload = required(payloads.get(p.key));
  if (!options.failure && isOutreach(p) && op.action !== 'revert' && mockMail.outcome !== 'sent') {
    // The mail fake's toggle: a lost Gmail answer is `outcome_unknown` and is never retried.
    finish(p, op, {
      ...options,
      failure: true,
      code: mockMail.outcome === 'unknown_outcome' ? 'outcome_unknown' : 'send_failed',
    });
    return;
  }
  if (options.failure) {
    p.op = null;
    p.error = {
      code: options.code ?? 'apply_failed',
      message:
        options.code === 'outcome_unknown'
          ? 'Gmail did not answer; the message may have been sent.'
          : 'The mock worker could not finish this operation.',
    };
    if (p.state === 'approved' && !options.settled) {
      transition(p, 'failed', op.userId, null, notify);
    } else {
      if (p.state === 'approved') p.state = 'failed';
      bump(p);
      if (notify) notice(p);
    }
    if (!options.settled && op.action !== 'revert') raiseFailed(p, op.userId);
    return;
  }
  if (op.action === 'revert') {
    const current = target(p);
    if (
      !current ||
      current.version !== p.applied?.version ||
      (isNote(p) && mockReview.revertConflict)
    ) {
      p.op = null;
      p.error = { code: 'revert_conflict', message: 'The target changed after this was applied.' };
      bump(p);
      if (notify) notice(p);
      return;
    }
    const ref = p.target_ref ?? p.applied.created_ref;
    if (ref) {
      if (isNote(p) && p.diff?.class === 'long_text') {
        revertProposedEdit(
          ref,
          p.key,
          swap(textValue(current.fields.body), p.diff.after_md, p.diff.before_md),
        );
      } else if (isLoopKind(p)) {
        // Nothing local to undo: the target belongs to a module the mock does not serve.
      } else if (p.class === 'entity_create') {
        const task = required(mockTasks.items.get(ref));
        mockTasks.items.delete(ref);
        commitChange([`entity:${ref}`, 'collection:tasks'], {
          ref,
          event_type: 'tasks.task.deleted',
          op: 'deleted',
          version: task.version + 1,
        });
      } else patchTarget(ref, required(payload.inverse));
    }
    p.op = null;
    p.error = null;
    transition(p, 'reverted', op.userId, op.note, notify);
    return;
  }
  const effective = { ...payload.fields, ...payload.edits };
  if (isLoopKind(p)) {
    if (p.class === 'entity_patch')
      effectiveDiff(p, required(target(p)).fields, effective, payload.edits ?? {});
    p.applied = { at: new Date().toISOString(), version: p.base_version ?? null };
  } else if (p.class === 'entity_create') {
    const task = createMockTask(
      textValue(effective.title),
      effective.status === 'done' ? 'done' : 'todo',
    );
    p.applied = { at: new Date().toISOString(), version: task.version, created_ref: task.key };
    p.target_ref = task.key;
  } else if (p.class === 'outbound_action') {
    if (isOutreach(p) && p.diff?.class === 'outbound_action') {
      const sentTo = Array.isArray(effective.to) ? (effective.to as string[]) : [];
      const cc = Array.isArray(effective.cc) ? (effective.cc as string[]) : [];
      const subject = typeof effective.subject === 'string' ? effective.subject : '';
      p.diff = {
        ...p.diff,
        recipients: sentTo,
        cc,
        subject,
        text: textValue(effective.text),
      };
      const person = MOCK_USERS.find((u) => u.user.id === op.userId)?.user;
      recordMockEmailSent({
        sender: {
          userKey: (person?.handle ?? '@unknown').replace(/^@/, ''),
          name: person?.display_name ?? 'Unknown',
        },
        subject,
        to: sentTo.map(addressOf),
        cc: cc.map(addressOf),
        subjectRefs: [],
        source: { kind: 'proposal', ref: p.key },
      });
    }
    p.applied = { at: new Date().toISOString(), version: null };
  } else if (isNote(p) && p.diff?.class === 'long_text') {
    const ref = required(p.target_ref);
    const note = required(mockNotes.notes.get(ref));
    const done = applyProposedEdit({
      noteKey: ref,
      proposal: p.key,
      markdown: swap(note.markdown, p.diff.before_md, p.diff.after_md),
      sourceRef: p.source_ref,
      userId: p.created_by,
    });
    p.applied = { at: new Date().toISOString(), version: done?.version ?? null };
  } else {
    const current = required(target(p));
    payload.inverse = current.fields;
    effectiveDiff(p, current.fields, effective, payload.edits ?? {});
    const version = patchTarget(required(p.target_ref), effective);
    p.applied = { at: new Date().toISOString(), version };
  }
  p.op = null;
  p.error = null;
  transition(p, p.decided_by === 'policy' ? 'auto_applied' : 'applied', op.userId, null, notify);
}

/** Finish every durable mock operation; silent failures mirror reconciler bookkeeping. */
export function settleOps(
  options: { outcome?: 'success' | 'failure'; notify?: boolean } = {},
): void {
  for (const [key, op] of held) {
    const p = mockReview.items.get(key);
    if (p?.op != null)
      finish(p, op, {
        failure: options.outcome === 'failure',
        notify: options.notify !== false,
        settled: true,
      });
  }
  held.clear();
}

function record(request: Request, body?: unknown): void {
  const url = new URL(request.url);
  mockReview.requests.push({
    method: request.method,
    path: url.pathname,
    query: url.searchParams,
    body,
    ifMatch: request.headers.get('If-Match'),
    idempotencyKey: request.headers.get('Idempotency-Key'),
  });
}
async function gate(): Promise<void> {
  if (mockReview.delayMs > 0) await delay(mockReview.delayMs);
}
function find(key: string): Proposal | undefined {
  return (
    mockReview.items.get(key.toUpperCase()) ??
    [...mockReview.items.values()].find((p) => p.id === key.toLowerCase())
  );
}
const invalid = (detail = 'Invalid review query') =>
  problem(400, 'invalid_query', 'Invalid query', { detail });
const uuidPattern = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
function filtersFor(params: URLSearchParams) {
  return {
    state: params.get('state'),
    source: params.get('source'),
    kind: params.get('kind'),
    target: params.get('target'),
    reviewer_me: params.get('reviewer') === 'me',
    test: params.get('test') === 'true',
  };
}
function validCursor(
  value: unknown,
): value is { filters: ReturnType<typeof filtersFor>; at: string; id: string } {
  if (
    !object(value) ||
    !object(value.filters) ||
    typeof value.at !== 'string' ||
    !Number.isFinite(Date.parse(value.at)) ||
    typeof value.id !== 'string' ||
    !uuidPattern.test(value.id)
  )
    return false;
  const f = value.filters;
  return (
    ['state', 'source', 'kind', 'target'].every((k) => f[k] === null || typeof f[k] === 'string') &&
    typeof f.reviewer_me === 'boolean' &&
    typeof f.test === 'boolean' &&
    (f.state === null || states.includes(f.state as ProposalState))
  );
}
function sameFilters(a: ReturnType<typeof filtersFor>, b: ReturnType<typeof filtersFor>): boolean {
  return (
    a.state === b.state &&
    a.source === b.source &&
    a.kind === b.kind &&
    a.target === b.target &&
    a.reviewer_me === b.reviewer_me &&
    a.test === b.test
  );
}
function list(request: Request, userId: string): Response {
  const params = listParams(request, [
    'state',
    'source',
    'kind',
    'target',
    'reviewer',
    'test',
    'cursor',
    'limit',
  ]);
  if (params instanceof Response) return invalid('Unknown or repeated query parameter');
  const limit = pageLimit(params);
  if (limit instanceof Response) return invalid('limit must be from 1 to 200');
  if (params.has('target')) {
    const target = parseRef(params.get('target') ?? '');
    if (!target.ok) return invalid('Invalid target reference');
    params.set('target', formatRef(target.value));
  }
  const filters = filtersFor(params);
  if (
    (filters.state !== null && !states.includes(filters.state as ProposalState)) ||
    (params.has('reviewer') && params.get('reviewer') !== 'me') ||
    (params.has('test') && !['true', 'false'].includes(params.get('test') ?? ''))
  )
    return invalid();
  let cursor: { at: string; id: string } | undefined;
  if (params.has('cursor')) {
    const decoded = decodeCursor(params.get('cursor') ?? '');
    if (!validCursor(decoded)) return invalid('Invalid cursor');
    if (!sameFilters(decoded.filters, filters)) return problem(400, 'cursor_mismatch');
    cursor = decoded;
  }
  const rows = [...mockReview.items.values()]
    .filter(
      (p) =>
        p.test === filters.test &&
        (!filters.test || filters.source !== null) &&
        (filters.state === null || p.state === filters.state) &&
        (filters.source === null || p.source_ref === filters.source) &&
        (filters.kind === null || p.kind === filters.kind) &&
        (filters.target === null || p.target_ref === filters.target) &&
        (!filters.reviewer_me || p.reviewers.includes(userId)) &&
        (!cursor ||
          Date.parse(p.created_at) < Date.parse(cursor.at) ||
          (Date.parse(p.created_at) === Date.parse(cursor.at) && p.id < cursor.id)),
    )
    .sort(
      (a, b) => Date.parse(b.created_at) - Date.parse(a.created_at) || b.id.localeCompare(a.id),
    );
  const items = rows.slice(0, limit),
    last = items.at(-1);
  return HttpResponse.json({
    items: items.map((p) => ({ ...p, diff: null, transitions: null })),
    next_cursor:
      rows.length > limit && last
        ? encodeCursor({ filters, at: last.created_at, id: last.id })
        : null,
  });
}

function validation(detail: string): Response {
  return problem(422, 'validation_failed', 'Invalid decision', { detail });
}
function validateBody(
  body: Record<string, unknown>,
  action: ProposalAction,
  p: Proposal,
): Response | undefined {
  if (body.note != null && (typeof body.note !== 'string' || Array.from(body.note).length > 2000))
    return validation('note must be at most 2000 characters');
  if (
    body.target_version != null &&
    (!Number.isSafeInteger(body.target_version) || Number(body.target_version) < 1)
  )
    return validation('target_version must be positive');
  if (action === 'reject') {
    if (!reasons.includes(body.reason_code as (typeof reasons)[number]))
      return validation('Unknown rejection reason');
    if (
      body.detail_code != null &&
      (typeof body.detail_code !== 'string' || !/^[a-z][a-z0-9_]{0,63}$/.test(body.detail_code))
    )
      return validation('detail_code must match [a-z][a-z0-9_]{0,63}');
  }
  if (
    action === 'approve' &&
    body.edits != null &&
    (!(['entity_patch', 'long_text'].includes(p.class) || isOutreach(p)) ||
      !object(body.edits) ||
      Object.keys(body.edits).some((f) => !Object.hasOwn(required(payloads.get(p.key)).fields, f)))
  )
    return validation('edits must name only the proposal fields on a patch or long text');
  if (action === 'approve' && isOutreach(p) && object(body.edits)) {
    const edits = body.edits;
    const addresses = (value: unknown): value is string[] =>
      Array.isArray(value) && value.every((v): v is string => typeof v === 'string');
    if (Object.hasOwn(edits, 'to') && (!addresses(edits.to) || edits.to.length === 0))
      return validation('Add at least one recipient');
    if (Object.hasOwn(edits, 'cc') && !addresses(edits.cc)) return validation('cc must be a list');
    if (
      Object.hasOwn(edits, 'subject') &&
      (typeof edits.subject !== 'string' || edits.subject.trim() === '')
    )
      return validation('A subject is required');
    if (Object.hasOwn(edits, 'text') && typeof edits.text !== 'string')
      return validation('text must be text');
  }
  return undefined;
}

async function decision(request: Request, key: string, action: ProposalAction): Promise<Response> {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  const body = await jsonBody(request);
  if (body instanceof Response) return body;
  record(request, body);
  const release = await replay.lock(request, auth.session.userId);
  try {
    await gate();
    if (roleOf(auth) === 'guest') return problem(403, 'forbidden');
    const repeated = replay.replay(request, auth.session.userId, body);
    if (repeated) return repeated;
    if (!request.headers.has('If-Match')) return problem(428, 'precondition_required');
    const version = expectedVersion(request);
    if (version instanceof Response) return version;
    const p = find(key);
    if (!p) return problem(404, 'not_found');
    // Rejection checks the version first; approve, retry and revert check state first.
    if (action === 'reject' && version !== p.version)
      return problem(412, 'version_conflict', 'This proposal changed', {
        current_version: p.version,
      });
    if (
      p.op != null ||
      p.test ||
      (action === 'retry'
        ? p.state !== 'failed'
        : action === 'revert'
          ? !['applied', 'auto_applied'].includes(p.state)
          : p.state !== 'pending' || p.decided_by === 'policy')
    )
      return problem(409, 'conflict', 'Wrong state', { detail: `The proposal is ${p.state}.` });
    if (version !== p.version)
      return problem(412, 'version_conflict', 'This proposal changed', {
        current_version: p.version,
      });
    if (
      action !== 'revert' &&
      roleOf(auth) !== 'admin' &&
      !p.reviewers.includes(auth.session.userId)
    )
      return problem(403, 'forbidden');
    const invalidBody = validateBody(body, action, p);
    if (invalidBody) return invalidBody;
    // The proposal stays pending and the version does not move: the person reconnects Google.
    if (action === 'approve' && isOutreach(p) && !mockHasGmailSend(auth.session.userId))
      return problem(409, 'conflict', 'Email is not enabled on your Google connection', {
        reason: 'mail_not_enabled',
      });
    // A send whose outcome is unknown may have left Gmail: Retry is refused (ADR-0110).
    if (action === 'retry' && isOutreach(p) && p.error?.code === 'outcome_unknown')
      return problem(409, 'conflict', 'This email is not retried', {
        reason: 'retry_refused',
        detail: 'Gmail did not answer; check your Sent folder before sending again.',
      });
    const current = target(p);
    if (isNote(p) && !current) return problem(404, 'not_found');
    if (action === 'revert') {
      if (
        p.class === 'outbound_action' ||
        !p.applied ||
        Date.now() > Date.parse(p.applied.at) + 30 * 86400_000
      )
        return problem(409, 'conflict');
    }
    const oldBase = p.base_version ?? null;
    const forcedStale = action === 'approve' && mockReview.staleNext && current !== undefined;
    if (forcedStale) mockReview.staleNext = false;
    if (
      (action === 'approve' || action === 'retry') &&
      current &&
      (forcedStale || (body.target_version ?? p.base_version) !== current.version)
    ) {
      if (action === 'approve') {
        p.stale_at = new Date().toISOString();
        bump(p);
        notice(p);
      }
      const response = problem(409, 'proposal_stale', 'The target changed', { current });
      response.headers.set('ETag', `"${String(p.version)}"`);
      return replay.remember(request, auth.session.userId, body, response);
    }
    const payload = required(payloads.get(p.key));
    const note = typeof body.note === 'string' ? body.note : null;
    if (action === 'reject' || action === 'approve') {
      p.decided_by = 'user';
      p.decision = {
        by: userActor(auth.session.userId),
        at: new Date().toISOString(),
        edited: action === 'approve' && object(body.edits) && Object.keys(body.edits).length > 0,
        note,
        reason_code: action === 'reject' ? (body.reason_code as (typeof reasons)[number]) : null,
        detail_code:
          action === 'reject' && typeof body.detail_code === 'string' ? body.detail_code : null,
        rebased_from:
          action === 'approve' && body.target_version != null && body.target_version !== oldBase
            ? oldBase
            : null,
      };
    }
    if (action === 'reject') {
      transition(p, 'rejected', auth.session.userId, note);
      resolveRequests(p);
    } else {
      if (action === 'approve' || action === 'retry') {
        if (current) p.base_version = current.version;
        if (action === 'approve')
          payload.edits = object(body.edits) ? structuredClone(body.edits) : null;
        else if (body.target_version != null && body.target_version !== oldBase && p.decision)
          p.decision.rebased_from = oldBase;
        p.stale_at = null;
        if (current && !isNote(p))
          effectiveDiff(
            p,
            current.fields,
            { ...payload.fields, ...payload.edits },
            payload.edits ?? {},
          );
      }
      if (action === 'approve') {
        p.error = null;
        transition(p, 'approved', auth.session.userId, note);
        resolveRequests(p);
      } else bump(p);
      const op: HeldOperation = {
        action: action === 'approve' ? 'apply' : action,
        userId: auth.session.userId,
        note,
      };
      p.op = op.action;
      notice(p);
      if (mockReview.holdOps) held.set(p.key, op);
      else {
        const failure = op.action !== 'revert' && mockReview.failNextApply;
        if (failure) mockReview.failNextApply = false;
        finish(p, op, { failure });
      }
    }
    if (action === 'revert' && p.op == null && p.error?.code === 'revert_conflict') {
      return replay.remember(
        request,
        auth.session.userId,
        body,
        problem(409, 'revert_conflict', 'The target changed after this was applied', {
          current: isNote(p) ? NOTE_CONFLICTS : (target(p) ?? null),
        }),
      );
    }
    return replay.remember(
      request,
      auth.session.userId,
      body,
      HttpResponse.json(p, { headers: etag(p.version) }),
    );
  } finally {
    release();
  }
}

export const reviewHandlers: HttpHandler[] = [
  http.get('/api/v1/review/proposals', async ({ request }) => {
    record(request);
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    await gate();
    return list(request, auth.session.userId);
  }),
  http.get<{ key: string }>('/api/v1/review/proposals/:key', async ({ params, request }) => {
    record(request);
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    await mockReview.holdDetail;
    await gate();
    const failure = mockReview.failDetail.get(params.key);
    if (failure !== undefined) return problem(failure, failure >= 500 ? 'internal' : 'forbidden');
    const p = find(params.key);
    if (!p) return problem(404, 'not_found');
    // A redacted proposal carries no diff for this reader.
    return HttpResponse.json(p.redacted ? { ...p, diff: null } : p, { headers: etag(p.version) });
  }),
  ...(['approve', 'reject', 'retry', 'revert'] as const).map((action) =>
    http.post<{ key: string }>(`/api/v1/review/proposals/:key\\:${action}`, ({ params, request }) =>
      decision(request, params.key, action),
    ),
  ),
];

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Expected mock review value');
  return value;
}
resetReviewState();
