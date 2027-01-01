import type { Paths } from '@wrapt/api-client/client';
import { MOCK_USERS } from './fixtures';

type AuditPage =
  Paths['/api/v1/admin/audit']['get']['responses'][200]['content']['application/json'];
type AuditDetail =
  Paths['/api/v1/admin/audit/{id}']['get']['responses'][200]['content']['application/json'];
type EventTypes =
  Paths['/api/v1/admin/events/types']['get']['responses'][200]['content']['application/json'];

export const AUDIT_IDS = {
  updated: '019a1960-0000-7000-8000-000000000001',
  created: '019a1960-0000-7000-8000-000000000002',
  agent: '019a1960-0000-7000-8000-000000000003',
  hidden: '019a1960-0000-7000-8000-000000000004',
  expired: '019a1960-0000-7000-8000-000000000005',
  security: '019a1960-0000-7000-8000-000000000006',
} as const;
const maya = MOCK_USERS[0]?.user.id ?? '';
const tom = MOCK_USERS[1]?.user.id ?? '';
const correlation = '019a1960-0000-7000-8000-000000000010';
const eventId = (n: number) => `019a1960-0000-7000-8000-${String(n).padStart(12, '0')}`;

/** Fictional, content-free audit metadata; times follow the mock clock for range examples. */
export function initialAuditEntries(now = Date.now()): AuditPage['items'] {
  const base = {
    actor: { type: 'user', user_id: maya },
    actor_user_id: maya,
    agent_ref: null,
    subject_ref: 'T-311',
    subject_id: eventId(20),
    request_id: eventId(11),
    correlation_id: correlation,
    outcome: 'success',
    category: 'domain_write',
    details: { changed_fields: ['status'] },
  };
  return [
    {
      ...base,
      id: AUDIT_IDS.updated,
      occurred_at: new Date(now - 60_000).toISOString(),
      action: 'tasks.updated',
      event_id: eventId(101),
    },
    {
      ...base,
      id: AUDIT_IDS.created,
      occurred_at: new Date(now - 120_000).toISOString(),
      action: 'tasks.created',
      event_id: eventId(102),
      details: { version: 1 },
    },
    {
      ...base,
      id: AUDIT_IDS.agent,
      occurred_at: new Date(now - 180_000).toISOString(),
      action: 'agent.tool_called',
      event_id: null,
      category: 'agent_call',
      actor: { type: 'agent', user_id: maya },
      agent_ref: 'TH-1',
      details: { tool: 'tasks.list' },
    },
    {
      ...base,
      id: AUDIT_IDS.hidden,
      occurred_at: new Date(now - 240_000).toISOString(),
      action: 'crm.company_updated',
      event_id: eventId(104),
      subject_ref: 'C-41',
    },
    {
      ...base,
      id: AUDIT_IDS.expired,
      occurred_at: new Date(now - 300_000).toISOString(),
      action: 'tasks.archived',
      event_id: eventId(105),
    },
    {
      ...base,
      id: AUDIT_IDS.security,
      occurred_at: new Date(now - 360_000).toISOString(),
      action: 'identity.role_changed',
      event_id: null,
      category: 'security',
      subject_ref: `user:${tom}`,
      subject_id: tom,
      outcome: 'denied',
      details: { role: 'member' },
    },
  ];
}

export function auditDetailFixture(id: string, now = Date.now()): AuditDetail | undefined {
  const entries = initialAuditEntries(now);
  const entry = entries.find((item) => item.id === id);
  if (!entry) return undefined;
  const summary = (item: AuditPage['items'][number]): AuditDetail['causes'][number] => ({
    id: item.event_id ?? item.id,
    type: item.action,
    occurred_at: item.occurred_at,
    subject_ref: item.subject_ref ?? '',
    actor: item.actor,
    audit_entry_id: item.id,
  });
  const hidden = id === AUDIT_IDS.hidden;
  const available = Boolean(entry.event_id) && id !== AUDIT_IDS.expired;
  return {
    entry: { ...entry, ip: '192.0.2.24', user_agent: 'Wrapt example browser' },
    event_state: available ? 'available' : entry.event_id ? 'expired' : 'none',
    event: available
      ? {
          id: entry.event_id ?? '',
          type: entry.action,
          schema_version: 1,
          occurred_at: entry.occurred_at,
          actor: entry.actor,
          subject: { id: entry.subject_id ?? '', ref: entry.subject_ref ?? '', version: 2 },
          payload: hidden ? null : { changes: { status: 'done' } },
          facets: hidden ? null : { module: 'tasks' },
          payload_hidden: hidden,
          causation_id: id === AUDIT_IDS.updated ? eventId(102) : null,
          correlation_id: correlation,
        }
      : null,
    causes:
      id === AUDIT_IDS.updated
        ? entries.filter((item) => item.id === AUDIT_IDS.created).map(summary)
        : [],
    effects:
      id === AUDIT_IDS.created
        ? entries.filter((item) => item.id === AUDIT_IDS.updated).map(summary)
        : [],
    related: entries.filter(
      (item) => item.id !== id && item.correlation_id === entry.correlation_id,
    ),
  };
}

export const auditEventTypes: EventTypes = {
  items: ['tasks.created', 'tasks.updated', 'crm.company_updated'].map((type) => ({
    type,
    module: type.split('.')[0] ?? 'tasks',
    emitter: 'module',
    newest_version: 1,
    versions: [{ version: 1, schema: { type: 'object' } }],
    activity: true,
    webhook_public: false,
  })),
};

export const SYSTEM_IDS = {
  job: eventId(201),
  discardedJob: eventId(202),
  cancelledJob: eventId(203),
  runningJob: eventId(204),
  workflow: eventId(301),
  deadLetter: eventId(401),
  visibleDeadLetter: eventId(402),
} as const;
type Setting =
  Paths['/api/v1/admin/settings/{key}']['get']['responses'][200]['content']['application/json'];
type Consumer =
  Paths['/api/v1/admin/events/consumers']['get']['responses'][200]['content']['application/json']['items'][number];
type DeadLetter =
  Paths['/api/v1/admin/events/dead-letters']['get']['responses'][200]['content']['application/json']['items'][number];
type Queue =
  Paths['/api/v1/admin/queues']['get']['responses'][200]['content']['application/json']['items'][number];
type Job = Paths['/api/v1/admin/jobs/{id}']['get']['responses'][200]['content']['application/json'];
type Workflow =
  Paths['/api/v1/admin/workflows/{id}']['get']['responses'][200]['content']['application/json'];
type SearchKind =
  Paths['/api/v1/admin/search/kinds']['get']['responses'][200]['content']['application/json']['items'][number];

/** Operational fixtures contain only the metadata the admin contract exposes. */
export function initialSystemState() {
  const at = '2026-10-25T10:00:00Z';
  const gate = { all: false, percentage: 0, users: [], groups: [] };
  const setting = (
    key: string,
    owner: string,
    description: string,
    schema: Record<string, unknown>,
    value: unknown,
    changes: Partial<Setting> = {},
  ): Setting => ({
    key,
    owner,
    description,
    schema,
    kind: 'value',
    admin_only: true,
    default: value,
    value: null,
    effective: value,
    invalid: false,
    version: 1,
    updated_at: null,
    updated_by: null,
    ...changes,
  });
  const settings: Setting[] = [
    setting(
      'system.maintenance',
      'system',
      'Read-only maintenance for the workspace.',
      {
        type: 'object',
        properties: { read_only: { type: 'boolean' }, message: { type: ['string', 'null'] } },
        required: ['read_only'],
        additionalProperties: false,
      },
      { read_only: false, message: null },
    ),
    setting(
      'system.instance_name',
      'system',
      'The name of this instance, shown on the sign-in pages.',
      {
        type: 'object',
        properties: { name: { type: 'string', minLength: 1, maxLength: 80 } },
        required: ['name'],
        additionalProperties: false,
      },
      { name: 'Acme' },
    ),
    setting(
      'events.enabled',
      'events',
      'Enable event processing for selected people and groups.',
      { type: 'object' },
      gate,
      { kind: 'gate' },
    ),
    setting('tasks.enabled', 'tasks', 'Enable the Tasks module.', { type: 'boolean' }, true, {
      value: true,
      updated_at: at,
      updated_by: { user_id: maya, via: { type: 'user', user_id: maya } },
    }),
    setting('jobs.limit', 'jobs', 'Worker limit.', { type: 'integer', minimum: 1, maximum: 32 }, 4),
    setting(
      'search.mode',
      'search',
      'Default reindex mode.',
      { type: 'string', enum: ['full', 'missing'] },
      'full',
    ),
    setting('system.labels', 'system', 'Workspace labels.', { type: 'object' }, { region: 'east' }),
    setting(
      'meetings.rules.import_hosted_by_others',
      'meetings',
      'Import notes of meetings organised outside the company.',
      { type: 'boolean' },
      true,
    ),
    setting(
      'meetings.rules.opt_out_markers',
      'meetings',
      'Words in a meeting title or description that mark it as not to be recorded.',
      { type: 'array', items: { type: 'string' } },
      ['[no-record]'],
    ),
    setting(
      'meetings.rules.opt_out_action',
      'meetings',
      'What an opt-out marker does: import the meeting as private, or skip it.',
      { type: 'string', enum: ['private', 'skip'] },
      'private',
    ),
    setting(
      'plugins.check_updates',
      'plugins',
      'Look for new versions of plugins once a day.',
      { type: 'boolean' },
      true,
    ),
    setting(
      'threads.default_agent',
      'threads',
      'The agent a new thread uses when the request names none.',
      { type: 'string', enum: ['claude', 'codex', 'opencode'] },
      'claude',
    ),
    setting(
      'threads.default_size',
      'threads',
      'The machine size a new thread gets when the request names none.',
      { type: 'string', enum: ['2x8', '4x16', '8x32'] },
      '4x16',
    ),
  ].sort((a, b) => a.key.localeCompare(b.key));
  const consumers: Consumer[] = [
    {
      name: 'search.index',
      registered: true,
      state: 'blocked',
      blocked_reason: 'failed',
      last_error: null,
      error_hidden: true,
      last_feed_seq: 105,
      head_feed_seq: 120,
      lag: 15,
      open_dead_letters: 1,
      updated_at: at,
    },
    {
      name: 'inbox.deliver',
      registered: true,
      state: 'active',
      blocked_reason: null,
      last_error: null,
      error_hidden: false,
      last_feed_seq: 120,
      head_feed_seq: 120,
      lag: 0,
      open_dead_letters: 1,
      updated_at: at,
    },
    {
      name: 'notes.index',
      registered: true,
      state: 'not_started',
      blocked_reason: null,
      last_error: null,
      error_hidden: false,
      last_feed_seq: null,
      head_feed_seq: 120,
      lag: 120,
      open_dead_letters: 0,
      updated_at: null,
    },
  ];
  const deadLetters: DeadLetter[] = [
    {
      id: SYSTEM_IDS.deadLetter,
      consumer: 'search.index',
      event_id: eventId(101),
      event_type: 'tasks.updated',
      subject_ref: 'T-311',
      feed_seq: 106,
      reason: 'failed',
      error: null,
      error_hidden: true,
      attempts: 3,
      parked_at: at,
      resolved_at: null,
    },
    {
      id: SYSTEM_IDS.visibleDeadLetter,
      consumer: 'inbox.deliver',
      event_id: eventId(102),
      event_type: 'tasks.created',
      subject_ref: 'T-311',
      feed_seq: 107,
      reason: 'failed',
      error: 'The demo delivery provider is unavailable.',
      error_hidden: false,
      attempts: 1,
      parked_at: at,
      resolved_at: null,
    },
  ];
  const queues: Queue[] = [
    {
      name: 'default',
      max_concurrency: 8,
      paused: false,
      available: 4,
      running: 2,
      retryable: 0,
      oldest_available_at: at,
    },
    {
      name: 'bulk',
      max_concurrency: 2,
      paused: true,
      available: 1,
      running: 0,
      retryable: 3,
      oldest_available_at: at,
    },
  ];
  const actor = { type: 'user', user_id: maya, agent_ref: null };
  const jobs: Job[] = [
    [SYSTEM_IDS.job, 'retryable'],
    [SYSTEM_IDS.discardedJob, 'discarded'],
    [SYSTEM_IDS.cancelledJob, 'cancelled'],
    [SYSTEM_IDS.runningJob, 'running'],
  ].map(([id = '', state = '']) => ({
    id,
    kind: state === 'running' ? 'events.replay' : 'search.backfill',
    queue: 'bulk',
    state,
    priority: 0,
    attempt: 2,
    max_attempts: 5,
    scheduled_at: at,
    attempted_at: null,
    finished_at: ['discarded', 'cancelled'].includes(state) ? at : null,
    created_at: at,
    actor,
    correlation_id: correlation,
    ordering_key: null,
    progress_pct: 25,
    args_keys: ['kinds', 'mode'],
    errors: [{ attempt: 1, at, code: 'provider_unavailable' }],
  }));
  const workflows: Workflow[] = [
    {
      run: {
        id: SYSTEM_IDS.workflow,
        kind: 'search.refresh',
        state: 'running',
        subject_ref: 'T-311',
        current_step: 'index',
        started_at: at,
        updated_at: at,
        finished_at: null,
        actor,
        correlation_id: correlation,
      },
      steps: [
        { name: 'await_approval', state: 'completed', attempt: 1, started_at: at, finished_at: at },
      ],
      signals: [{ name: 'approved', received_at: at }],
      jobs: jobs.slice(0, 1),
    },
  ];
  const searchKinds: SearchKind[] = [
    {
      kind: 'task',
      running: false,
      run_started_at: at,
      completed_at: at,
      cleanup_blocked: false,
    },
    {
      kind: 'note',
      running: true,
      run_started_at: at,
      completed_at: null,
      cleanup_blocked: true,
    },
  ];
  return { settings, consumers, deadLetters, queues, jobs, workflows, searchKinds };
}
