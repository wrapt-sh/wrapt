import type { Paths } from '@wrapt/api-client/client';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { auditDetailFixture, auditEventTypes, initialAuditEntries } from './admin-fixtures';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  expectedVersion,
  etag,
  jsonBody,
  versionConflict,
  object,
  problem,
  roleOf,
} from './http';
import { mockState } from './state';

type ExportBody =
  Paths['/api/v1/admin/audit:export']['post']['requestBody']['content']['application/json'];
const noStore = { 'Cache-Control': 'no-store' };
const categories = ['security', 'domain_write', 'sensitive_read', 'agent_call'];
export const adminMockState = { auditExportTooManyRows: false };

function requireAdmin(request?: Request): Response | undefined {
  const auth = request ? authenticateUnsafe(request) : authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin' ? undefined : problem(403, 'forbidden');
}

function filtersFromParams(params: URLSearchParams): Omit<ExportBody, 'format'> {
  return {
    ...(params.has('category')
      ? { category: params.getAll('category').flatMap((value) => value.split(',')) }
      : {}),
    ...Object.fromEntries(
      [
        'actor_user_id',
        'actor_type',
        'agent_ref',
        'subject_ref',
        'action',
        'outcome',
        'from',
        'to',
      ].flatMap((key) => (params.has(key) ? [[key, params.get(key)]] : [])),
    ),
  };
}

function validate(filters: Omit<ExportBody, 'format'>): Response | undefined {
  if (filters.category?.some((category) => !categories.includes(category)))
    return problem(400, 'invalid_query', 'Invalid category');
  if (
    (filters.from && !Number.isFinite(Date.parse(filters.from))) ||
    (filters.to && !Number.isFinite(Date.parse(filters.to)))
  )
    return problem(400, 'invalid_query', 'Invalid time');
  if (filters.from && filters.to && Date.parse(filters.from) >= Date.parse(filters.to))
    return problem(400, 'invalid_query', 'From must be before To');
  return undefined;
}

function matchingEntries(filters: Omit<ExportBody, 'format'>, now: number) {
  return initialAuditEntries(now).filter(
    (entry) =>
      (!filters.category?.length || filters.category.includes(entry.category)) &&
      (!filters.actor_user_id || filters.actor_user_id === entry.actor_user_id) &&
      (!filters.actor_type ||
        (object(entry.actor) && entry.actor['type'] === filters.actor_type)) &&
      (!filters.agent_ref || entry.agent_ref === filters.agent_ref) &&
      (!filters.subject_ref || entry.subject_ref === filters.subject_ref) &&
      (!filters.outcome || entry.outcome === filters.outcome) &&
      (!filters.action ||
        (filters.action.endsWith('.*')
          ? entry.action.startsWith(filters.action.slice(0, -1))
          : entry.action === filters.action)) &&
      (!filters.from || Date.parse(entry.occurred_at) >= Date.parse(filters.from)) &&
      (!filters.to || Date.parse(entry.occurred_at) < Date.parse(filters.to)),
  );
}

const exportFields = [
  'occurred_at',
  'category',
  'action',
  'outcome',
  'actor_type',
  'actor_user_id',
  'agent_ref',
  'subject_ref',
  'subject_id',
  'event_id',
  'correlation_id',
  'request_id',
  'details',
] as const;
function csvField(value: unknown) {
  let text = value == null ? '' : typeof value === 'string' ? value : JSON.stringify(value);
  if (/^[=+\-@\t\r]/.test(text)) text = `'${text}`;
  return /[,"\r\n]/.test(text) ? `"${text.replaceAll('"', '""')}"` : text;
}

/** Admin Audit and System routes. */
export const adminHandlers: HttpHandler[] = [
  http.get('/api/v1/admin/audit', ({ request }) => {
    const denied = requireAdmin();
    if (denied) return denied;
    const params = new URL(request.url).searchParams;
    const filters = filtersFromParams(params),
      invalid = validate(filters);
    if (invalid) return invalid;
    const binding = JSON.stringify(filters);
    const raw = params.get('cursor');
    const cursor = raw ? decodeCursor(raw) : undefined;
    if (raw && (!object(cursor) || cursor['binding'] !== binding))
      return problem(400, 'cursor_mismatch');
    const offset = object(cursor) && typeof cursor['offset'] === 'number' ? cursor['offset'] : 0;
    const now = object(cursor) && typeof cursor['now'] === 'number' ? cursor['now'] : Date.now();
    const limit = Number(params.get('limit') ?? 50);
    if (!Number.isInteger(limit) || limit < 1 || limit > 200)
      return problem(400, 'invalid_query', 'Invalid limit');
    const entries = matchingEntries(filters, now);
    return HttpResponse.json(
      {
        items: entries.slice(offset, offset + limit),
        next_cursor:
          offset + limit < entries.length
            ? encodeCursor({ offset: offset + limit, binding, now })
            : null,
      },
      { headers: noStore },
    );
  }),
  http.get('/api/v1/admin/audit/:id', ({ params }) => {
    const denied = requireAdmin();
    if (denied) return denied;
    const detail = auditDetailFixture(String(params['id']));
    return detail ? HttpResponse.json(detail, { headers: noStore }) : problem(404, 'not_found');
  }),
  http.post('/api/v1/admin/audit\\:export', async ({ request }) => {
    const denied = requireAdmin(request);
    if (denied) return denied;
    if (mockState.stepUpRequired || Date.now() - mockState.authTime > 15 * 60_000)
      return problem(403, 'step_up_required');
    const body: unknown = await request.json();
    if (!object(body) || !['csv', 'jsonl'].includes(String(body['format'])))
      return problem(400, 'invalid_query', 'Invalid format');
    const filters = body as ExportBody;
    const invalid = validate(filters);
    if (invalid) return invalid;
    if (adminMockState.auditExportTooManyRows)
      return HttpResponse.json(
        {
          type: 'https://wrapt.example/problems/validation_failed',
          title: 'Too many rows',
          status: 422,
          code: 'validation_failed',
          errors: [{ field: 'filters', code: 'too_many_rows', limit: 10000 }],
        },
        { status: 422, headers: { ...noStore, 'Content-Type': 'application/problem+json' } },
      );
    const rows = matchingEntries(filters, Date.now()).map((entry) => ({
      ...entry,
      actor_type: object(entry.actor) ? entry.actor['type'] : 'system',
    }));
    const jsonl = filters.format === 'jsonl';
    const text = jsonl
      ? rows
          .map((row) =>
            JSON.stringify(Object.fromEntries(exportFields.map((field) => [field, row[field]]))),
          )
          .join('\n') + (rows.length ? '\n' : '')
      : [
          exportFields.join(','),
          ...rows.map((row) => exportFields.map((field) => csvField(row[field])).join(',')),
        ].join('\r\n') + '\r\n';
    const filename = `wrapt-audit-${new Date().toISOString().slice(0, 10)}.${filters.format}`;
    return new HttpResponse(text, {
      headers: {
        ...noStore,
        'Content-Type': jsonl ? 'application/x-ndjson' : 'text/csv; charset=utf-8',
        'Content-Disposition': `attachment; filename="${filename}"`,
      },
    });
  }),
  http.get('/api/v1/admin/events/types', () => {
    const denied = requireAdmin();
    if (denied) return denied;
    return HttpResponse.json(auditEventTypes, { headers: noStore });
  }),
];

function systemWriteAccess(
  request: Request,
  stepUp = false,
  settings = false,
): Response | undefined {
  const denied = requireAdmin(request);
  if (denied) return denied;
  const maintenance = mockState.system.settings.find(
    (setting) => setting.key === 'system.maintenance',
  )?.effective;
  if (!settings && object(maintenance) && maintenance['read_only'] === true)
    return problem(503, 'maintenance', 'Read-only maintenance');
  if (stepUp && (mockState.stepUpRequired || Date.now() - mockState.authTime > 15 * 60_000))
    return problem(403, 'step_up_required');
  return undefined;
}

function mergePatch(target: unknown, patch: unknown): unknown {
  if (!object(patch)) return patch;
  const removed = new Set(
    Object.entries(patch)
      .filter(([, value]) => value === null)
      .map(([key]) => key),
  );
  const result: Record<string, unknown> = Object.fromEntries(
    Object.entries(object(target) ? target : {}).filter(([key]) => !removed.has(key)),
  );
  for (const [key, value] of Object.entries(patch)) {
    if (value !== null) result[key] = mergePatch(result[key], value);
  }
  return result;
}
function validSetting(schema: Record<string, unknown>, value: unknown): boolean {
  const type = schema['type'];
  if (Array.isArray(type))
    return type.some((entry) => validSetting({ ...schema, type: entry }, value));
  if (type === 'boolean' && typeof value !== 'boolean') return false;
  if (type === 'string' && typeof value !== 'string') return false;
  if (type === 'null' && value !== null) return false;
  if (
    (type === 'integer' || type === 'number') &&
    (typeof value !== 'number' ||
      !Number.isFinite(value) ||
      (type === 'integer' && !Number.isInteger(value)))
  )
    return false;
  if (
    typeof value === 'number' &&
    ((typeof schema['minimum'] === 'number' && value < schema['minimum']) ||
      (typeof schema['maximum'] === 'number' && value > schema['maximum']))
  )
    return false;
  if (Array.isArray(schema['enum']) && !schema['enum'].includes(value)) return false;
  if (type === 'array') {
    if (!Array.isArray(value)) return false;
    const items = schema['items'];
    if (object(items) && value.some((entry) => !validSetting(items, entry))) return false;
  }
  if (type === 'object') {
    if (!object(value)) return false;
    if (
      Array.isArray(schema['required']) &&
      schema['required'].some((key) => typeof key === 'string' && !(key in value))
    )
      return false;
    const props = object(schema['properties']) ? schema['properties'] : {};
    if (
      schema['additionalProperties'] === false &&
      Object.keys(value).some((key) => !(key in props))
    )
      return false;
    for (const [key, entry] of Object.entries(value))
      if (object(props[key]) && !validSetting(props[key], entry)) return false;
  }
  return true;
}
function updateOpenCounts() {
  for (const consumer of mockState.system.consumers)
    consumer.open_dead_letters = mockState.system.deadLetters.filter(
      (letter) => letter.consumer === consumer.name && !letter.resolved_at,
    ).length;
}

adminHandlers.push(
  http.get(
    '/api/v1/admin/settings',
    () =>
      requireAdmin() ??
      HttpResponse.json({ items: mockState.system.settings }, { headers: noStore }),
  ),
  http.get('/api/v1/admin/settings/:key', ({ params }) => {
    const denied = requireAdmin();
    if (denied) return denied;
    const setting = mockState.system.settings.find((item) => item.key === params['key']);
    return setting
      ? HttpResponse.json(setting, { headers: { ...noStore, ...etag(setting.version) } })
      : problem(404, 'not_found');
  }),
  http.patch('/api/v1/admin/settings/:key', async ({ request, params }) => {
    const denied = systemWriteAccess(request, true, true);
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    if (!('value' in body) || Object.keys(body).some((key) => key !== 'value'))
      return problem(422, 'validation_failed', 'A value is required.');
    const setting = mockState.system.settings.find((item) => item.key === params['key']);
    if (!setting) return problem(404, 'not_found');
    const expected = expectedVersion(request);
    if (expected instanceof Response) return expected;
    if (expected === undefined) return problem(428, 'precondition_required');
    if (setting.version !== expected) return versionConflict(setting);
    const value =
      body['value'] === null ? setting.default : mergePatch(setting.effective, body['value']);
    if (!validSetting(setting.schema, value))
      return problem(422, 'validation_failed', 'Invalid setting value.', {
        detail: 'The value does not match the setting schema.',
      });
    if (
      setting.kind === 'gate' &&
      (!object(value) ||
        typeof value['all'] !== 'boolean' ||
        typeof value['percentage'] !== 'number' ||
        !Number.isInteger(value['percentage']) ||
        value['percentage'] < 0 ||
        value['percentage'] > 100 ||
        !Array.isArray(value['users']) ||
        !Array.isArray(value['groups']))
    )
      return problem(422, 'validation_failed', 'Invalid gate value.');
    setting.value = body['value'] === null ? null : value;
    setting.effective = value;
    setting.invalid = false;
    setting.version += 1;
    setting.updated_at = new Date().toISOString();
    const auth = authenticate();
    if (!(auth instanceof Response))
      setting.updated_by = {
        user_id: auth.session.userId,
        via: { type: 'user', user_id: auth.session.userId },
      };
    return HttpResponse.json(setting, { headers: { ...noStore, ...etag(setting.version) } });
  }),
  http.get(
    '/api/v1/admin/events/consumers',
    () =>
      requireAdmin() ??
      HttpResponse.json({ items: mockState.system.consumers }, { headers: noStore }),
  ),
  ...(['unblock', 'reset', 'replay'] as const).map((command) =>
    http.post(`/api/v1/admin/events/consumers/:name\\:${command}`, async ({ request, params }) => {
      const denied = systemWriteAccess(request, command === 'reset');
      if (denied) return denied;
      const consumer = mockState.system.consumers.find((item) => item.name === params['name']);
      if (!consumer || !consumer.registered) return problem(404, 'not_found');
      if (command === 'reset') {
        const body = await jsonBody(request);
        if (body instanceof Response) return body;
        const to = body['to_feed_seq'];
        if (
          typeof to !== 'number' ||
          !Number.isSafeInteger(to) ||
          to < 0 ||
          to > consumer.head_feed_seq
        )
          return problem(422, 'validation_failed', 'Position must be between zero and the head.');
        consumer.last_feed_seq = to;
        consumer.lag = consumer.head_feed_seq - to;
      }
      if (command === 'replay') {
        const open = mockState.system.deadLetters.filter(
          (letter) => letter.consumer === consumer.name && !letter.resolved_at,
        );
        for (const letter of open) letter.resolved_at = new Date().toISOString();
        updateOpenCounts();
        return HttpResponse.json(
          { replayed: open.length, resolved: open.length, still_parked: 0 },
          { headers: noStore },
        );
      }
      consumer.state = 'active';
      consumer.blocked_reason = null;
      consumer.last_error = null;
      consumer.error_hidden = false;
      consumer.updated_at = new Date().toISOString();
      return HttpResponse.json(consumer, { headers: noStore });
    }),
  ),
  http.get('/api/v1/admin/events/dead-letters', ({ request }) => {
    const denied = requireAdmin();
    if (denied) return denied;
    const q = new URL(request.url).searchParams,
      state = q.get('state') ?? 'open';
    if (!['open', 'resolved', 'all'].includes(state)) return problem(422, 'invalid_query');
    const items = mockState.system.deadLetters.filter(
      (letter) =>
        (!q.get('consumer') || letter.consumer === q.get('consumer')) &&
        (state === 'all' || (state === 'open' ? !letter.resolved_at : Boolean(letter.resolved_at))),
    );
    const offset = Number(q.get('cursor') ?? 0),
      limit = Number(q.get('limit') ?? 50);
    return HttpResponse.json(
      {
        items: items.slice(offset, offset + limit),
        next_cursor: offset + limit < items.length ? String(offset + limit) : null,
      },
      { headers: noStore },
    );
  }),
  ...(['retry', 'skip'] as const).map((command) =>
    http.post(`/api/v1/admin/events/dead-letters/:id\\:${command}`, ({ request, params }) => {
      const denied = systemWriteAccess(request, command === 'skip');
      if (denied) return denied;
      const letter = mockState.system.deadLetters.find((item) => item.id === params['id']);
      if (!letter) return problem(404, 'not_found');
      if (letter.resolved_at || !letter.event_type) return problem(409, 'conflict');
      // The hidden fixture models a handler that still fails; Retry keeps it parked with another attempt.
      if (command === 'skip' || !letter.error_hidden) letter.resolved_at = new Date().toISOString();
      if (command === 'retry') letter.attempts += 1;
      updateOpenCounts();
      return HttpResponse.json(
        command === 'retry'
          ? { resolved: Boolean(letter.resolved_at), dead_letter: letter }
          : letter,
        { headers: noStore },
      );
    }),
  ),
  http.get(
    '/api/v1/admin/queues',
    () =>
      requireAdmin() ?? HttpResponse.json({ items: mockState.system.queues }, { headers: noStore }),
  ),
  ...(['pause', 'resume'] as const).map((command) =>
    http.post(`/api/v1/admin/queues/:name\\:${command}`, ({ request, params }) => {
      const denied = systemWriteAccess(request);
      if (denied) return denied;
      const queue = mockState.system.queues.find((item) => item.name === params['name']);
      if (!queue) return problem(404, 'not_found');
      queue.paused = command === 'pause';
      return HttpResponse.json(queue, { headers: noStore });
    }),
  ),
  http.get('/api/v1/admin/jobs', ({ request }) => {
    const denied = requireAdmin();
    if (denied) return denied;
    const q = new URL(request.url).searchParams;
    const state = q.get('state');
    if (
      state !== null &&
      !['available', 'running', 'retryable', 'completed', 'cancelled', 'discarded'].includes(state)
    )
      return problem(400, 'invalid_query', 'Invalid job state');
    const items = mockState.system.jobs.filter((job) =>
      ['queue', 'state', 'kind'].every(
        (field) => !q.get(field) || job[field as 'queue' | 'state' | 'kind'] === q.get(field),
      ),
    );
    const offset = Number(q.get('cursor') ?? 0),
      limit = Number(q.get('limit') ?? 50);
    return HttpResponse.json(
      {
        items: items.slice(offset, offset + limit),
        next_cursor: offset + limit < items.length ? String(offset + limit) : null,
      },
      { headers: noStore },
    );
  }),
  http.get('/api/v1/admin/jobs/:id', ({ params }) => {
    const denied = requireAdmin();
    if (denied) return denied;
    const job = mockState.system.jobs.find((item) => item.id === params['id']);
    return job ? HttpResponse.json(job, { headers: noStore }) : problem(404, 'not_found');
  }),
  ...(['retry', 'cancel'] as const).map((command) =>
    http.post(`/api/v1/admin/jobs/:id\\:${command}`, ({ request, params }) => {
      const denied = systemWriteAccess(request, command === 'cancel');
      if (denied) return denied;
      const job = mockState.system.jobs.find((item) => item.id === params['id']);
      if (!job) return problem(404, 'not_found');
      if (command === 'retry' && !['retryable', 'discarded', 'cancelled'].includes(job.state))
        return problem(409, 'conflict');
      job.state = command === 'retry' ? 'available' : 'cancelled';
      job.finished_at = command === 'retry' ? null : new Date().toISOString();
      return HttpResponse.json(job, { headers: noStore });
    }),
  ),
  http.get('/api/v1/admin/workflows', ({ request }) => {
    const denied = requireAdmin();
    if (denied) return denied;
    const q = new URL(request.url).searchParams;
    return HttpResponse.json(
      {
        items: mockState.system.workflows
          .map((detail) => detail.run)
          .filter(
            (run) =>
              (!q.get('kind') || run.kind === q.get('kind')) &&
              (!q.get('state') || run.state === q.get('state')) &&
              (!q.get('subject') || run.subject_ref === q.get('subject')),
          ),
      },
      { headers: noStore },
    );
  }),
  http.get('/api/v1/admin/workflows/:id', ({ params }) => {
    const denied = requireAdmin();
    if (denied) return denied;
    const workflow = mockState.system.workflows.find((item) => item.run.id === params['id']);
    return workflow ? HttpResponse.json(workflow, { headers: noStore }) : problem(404, 'not_found');
  }),
  http.post('/api/v1/admin/workflows/:id\\:cancel', async ({ request, params }) => {
    const denied = systemWriteAccess(request, true);
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    if (typeof body['reason'] !== 'string' || !body['reason'].trim())
      return problem(422, 'validation_failed');
    const workflow = mockState.system.workflows.find((item) => item.run.id === params['id']);
    if (!workflow) return problem(404, 'not_found');
    workflow.run.state = 'cancelled';
    workflow.run.finished_at = new Date().toISOString();
    workflow.run.updated_at = workflow.run.finished_at;
    for (const job of workflow.jobs)
      if (!['completed', 'cancelled', 'discarded'].includes(job.state)) {
        job.state = 'cancelled';
        job.finished_at = workflow.run.finished_at;
      }
    return HttpResponse.json(workflow, { headers: noStore });
  }),
  http.get(
    '/api/v1/admin/search/kinds',
    () =>
      requireAdmin() ??
      HttpResponse.json({ items: mockState.system.searchKinds }, { headers: noStore }),
  ),
  http.post('/api/v1/admin/search\\:reindex', async ({ request }) => {
    const denied = systemWriteAccess(request);
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const kinds = body['kinds'],
      mode = body['mode'] ?? 'full';
    if (
      (mode !== 'full' && mode !== 'missing') ||
      (kinds != null &&
        (!Array.isArray(kinds) ||
          kinds.some((kind) => !mockState.system.searchKinds.some((item) => item.kind === kind))))
    )
      return problem(422, 'validation_failed', 'Unknown kind or mode.');
    const template = mockState.system.jobs[0];
    if (!template) return problem(503, 'service_unavailable');
    const job = {
      ...structuredClone(template),
      id: crypto.randomUUID(),
      state: 'available',
      attempt: 0,
      errors: [],
      finished_at: null,
      progress_pct: null,
      created_at: new Date().toISOString(),
    };
    mockState.system.jobs.unshift(job);
    return HttpResponse.json({ job_id: job.id }, { status: 202, headers: noStore });
  }),
);
