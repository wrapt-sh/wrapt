import type {
  OutreachDraftList,
  OutreachSendBody,
  OutreachSendList,
  OutreachSendRequest,
  OutreachSourceKind,
  OutreachSourceRef,
} from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { mockPartnerCampaignKey, recordMockPartnerMail } from './campaigns';
import { recordMockEmailSent } from './crm';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  jsonBody,
  listParams,
  object,
  problem,
  type Authed,
} from './http';
import { mockHasGmailSend } from './integrations';
import { initialMockSends, MOCK_SEND_ID, type MockSend } from './mail-fixtures';

/**
 * The mock of ADR-0110's outreach endpoints (the generated `outreach_messages_*` operations, as ML1b
 * built them): send once per `Idempotency-Key` header (a same-session replay is the platform's
 * `409 conflict`, `completed_status` 201), list the caller's own sends with keyset paging. A send needs the caller's Google connection to hold
 * `gmail.send` (else `409 mail_not_enabled`); a sent one adds an `email.sent` item to the CRM
 * timeline and, from a partner, a `mail_sent` event to the partner.
 */

const noStore = { 'Cache-Control': 'no-store' };
const EMAIL = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
const SOURCES: readonly OutreachSourceKind[] = [
  'crm_person',
  'crm_company',
  'campaign_partner',
  'proposal',
  'meeting',
  'loop_run',
];
const MAX_RECIPIENTS = 20;
const MAX_SUBJECT = 200;
const MAX_BODY_BYTES = 100 * 1024;
/** The `ref` shape per source kind (ML1b plan section 3.2); anything else is `source_forbidden`. */
const SOURCE_REF: Record<OutreachSourceKind, RegExp> = {
  crm_person: /^P-\d+$/,
  crm_company: /^C-\d+$/,
  proposal: /^PC-\d+$/,
  meeting: /^M-\d+$/,
  loop_run: /^L-\d+\/run-\d+$/,
  campaign_partner: /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i,
};
const SUBJECT_REF = /^[A-Z]+-\d+$/;

/** What the next accepted send ends as (tests): `unknown_outcome` is Gmail's lost answer. */
export type MockSendOutcome = 'sent' | 'failed' | 'unknown_outcome';

export const mockMail = {
  sends: initialMockSends(),
  seq: 3,
  outcome: 'sent' as MockSendOutcome,
  /** Every accepted `POST`, as the server counted it (a replay of a key is not counted). */
  accepted: 0,
};

/** Restores the seeded sends and clears the toggles. */
export function resetMockMail(): void {
  mockMail.sends = initialMockSends();
  mockMail.seq = 3;
  mockMail.outcome = 'sent';
  mockMail.accepted = 0;
}

/** For tests: how the next accepted send ends. */
export function setMockSendOutcome(outcome: MockSendOutcome): void {
  mockMail.outcome = outcome;
}

/** A validated body: the optional lists are filled in. */
type Valid = OutreachSendBody & { cc: string[]; subject_refs: string[] };

interface FieldError {
  pointer: string;
  code: string;
  message: string;
}
const strings = (value: unknown): string[] | undefined =>
  Array.isArray(value) && value.every((v): v is string => typeof v === 'string')
    ? value
    : undefined;
const headerSafe = (value: string) => !/[\r\n]/.test(value);

/** The validation of ADR-0110 section 3: addresses, at most 20 recipients, subject, body, header injection. */
function validate(body: Record<string, unknown>): {
  errors: FieldError[];
  value?: Valid;
} {
  const errors: FieldError[] = [];
  const bad = (pointer: string, code: string, message: string) =>
    errors.push({ pointer, code, message });
  const to = strings(body['to']);
  const cc = strings(body['cc'] ?? []);
  if (!to) bad('/to', 'invalid', 'to must be a list of addresses');
  if (!cc) bad('/cc', 'invalid', 'cc must be a list of addresses');
  for (const [pointer, list] of [
    ['/to', to],
    ['/cc', cc],
  ] as const)
    list?.forEach((address, i) => {
      if (!headerSafe(address))
        bad(`${pointer}/${String(i)}`, 'header_injection', 'An address is one line');
      else if (!EMAIL.test(address))
        bad(
          `${pointer}/${String(i)}`,
          'invalid_recipient',
          `${address} is not a valid email address`,
        );
    });
  // The closed code set has no separate code for an empty list (ADR-0110 as implemented: ML1b).
  if (to && to.length === 0) bad('/to', 'too_many_recipients', 'Add at least one recipient');
  if (to && cc && to.length + cc.length > MAX_RECIPIENTS)
    bad('/to', 'too_many_recipients', 'At most 20 recipients in To and Cc together');
  const subject = body['subject'];
  if (typeof subject !== 'string' || subject.trim() === '')
    bad('/subject', 'required', 'A subject is required');
  else if (subject.length > MAX_SUBJECT)
    bad('/subject', 'subject_too_long', 'At most 200 characters');
  else if (!headerSafe(subject)) bad('/subject', 'header_injection', 'A subject is one line');
  const text = body['body_md'];
  if (typeof text !== 'string') bad('/body_md', 'required', 'body_md is required');
  else if (new TextEncoder().encode(text).length > MAX_BODY_BYTES)
    bad('/body_md', 'body_too_large', 'At most 100 KB');
  const refs = strings(body['subject_refs'] ?? []);
  if (!refs || !refs.every((r) => SUBJECT_REF.test(r)))
    bad('/subject_refs', 'source_forbidden', 'subject_refs must be a list of keys');
  const source = body['source_ref'];
  const known =
    object(source) &&
    (SOURCES as readonly string[]).includes(String(source['kind'])) &&
    typeof source['ref'] === 'string' &&
    SOURCE_REF[source['kind'] as OutreachSourceKind].test(source['ref']);
  if (source != null && !known)
    bad('/source_ref', 'source_forbidden', 'Unknown or malformed source');
  if (errors.length > 0 || !to || !cc || !refs) return { errors };
  return {
    errors,
    value: {
      to,
      cc,
      subject: String(subject).trim(),
      body_md: String(text),
      subject_refs: refs,
      ...(source != null ? { source_ref: source as unknown as OutreachSourceRef } : {}),
    },
  };
}

/**
 * The platform idempotency layer's refusal of a completed key in the same session: `409 conflict`
 * with `completed_status` (the stored outcome's status), no row and no reason. The send went out.
 */
function replayRefused(): Response {
  return problem(409, 'conflict', 'This request was already completed', {
    completed_status: 201,
  });
}

function created(send: OutreachSendRequest): Response {
  return HttpResponse.json(send, {
    status: 201,
    headers: { ...noStore, Location: `/api/v1/outreach/messages/${send.id}` },
  });
}

function record(auth: Authed, message: Valid): void {
  const source = message.source_ref;
  recordMockEmailSent({
    sender: {
      userKey: auth.user.user.id,
      name: auth.user.user.display_name,
    },
    subject: message.subject,
    to: message.to,
    cc: message.cc,
    subjectRefs: message.subject_refs,
    source: source
      ? {
          kind: source.kind,
          ref: source.ref,
          campaignRef:
            source.kind === 'campaign_partner'
              ? (mockPartnerCampaignKey(source.ref) ?? null)
              : null,
        }
      : { kind: 'hand' },
  });
  if (source?.kind === 'campaign_partner')
    recordMockPartnerMail(source.ref, auth.user.user.id, message.subject);
}

/** `(created_at, id)` descending, keyset: what comes after the cursor's row. */
function after(send: OutreachSendRequest, cursor: { at: string; id: string }): boolean {
  return send.created_at < cursor.at || (send.created_at === cursor.at && send.id < cursor.id);
}

export const mailHandlers: HttpHandler[] = [
  http.post('/api/v1/outreach/messages', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (auth.user.role === 'guest')
      return problem(403, 'forbidden', 'Guests cannot send email', {
        reason: 'principal_not_allowed',
      });
    const raw = await jsonBody(request);
    if (raw instanceof Response) return raw;
    const { errors, value } = validate(raw);
    if (!value) return problem(422, 'validation', 'The message is not valid', { errors });
    // The key is ONLY the header (ADR-0004); the transport always sends one.
    const key = request.headers.get('Idempotency-Key')?.trim() ?? '';
    if (key === '')
      return problem(422, 'validation', 'Idempotency-Key is required', {
        errors: [{ pointer: '/Idempotency-Key', code: 'required', message: 'Required' }],
      });
    const userId = auth.user.user.id;
    const print = JSON.stringify(value);
    // The same key again is refused as a completed replay (a double click, a retry); the same key
    // on a different message is refused as a reused key. Nothing is stored either way.
    const known = mockMail.sends.find((s) => s.userId === userId && s.key === key);
    if (known) {
      if (known.print !== undefined && known.print !== print)
        return problem(
          422,
          'idempotency_key_reused',
          'The Idempotency-Key was used for another message',
          { reason: 'idempotency_key_reused' },
        );
      return replayRefused();
    }
    if (!mockHasGmailSend(userId))
      return problem(409, 'conflict', 'Email is not enabled', {
        reason: 'mail_not_enabled',
        detail: 'Reconnect Google to let Wrapt send email you write.',
      });
    mockMail.seq += 1;
    mockMail.accepted += 1;
    const now = new Date().toISOString();
    const failed = mockMail.outcome !== 'sent';
    const send: OutreachSendRequest = {
      id: MOCK_SEND_ID(mockMail.seq),
      status: failed ? 'failed' : 'sent',
      to: value.to,
      cc: value.cc,
      subject: value.subject,
      ...(failed
        ? {
            error_code:
              mockMail.outcome === 'unknown_outcome' ? 'unknown_outcome' : 'provider_rejected',
          }
        : { sent_at: now }),
      ...(value.source_ref ? { source_ref: value.source_ref } : {}),
      subject_refs: value.subject_refs,
      created_at: now,
      sender: { name: auth.user.user.display_name, address: auth.user.user.email },
    };
    const entry: MockSend = { userId, key, print, request: send };
    mockMail.sends.push(entry);
    if (!failed) record(auth, value);
    return created(send);
  }),

  http.get('/api/v1/outreach/messages', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = listParams(request, [
      'source_kind',
      'source_ref',
      'cursor',
      'limit',
      'all',
      'project',
    ]);
    if (params instanceof Response) return params;
    // A bad limit is a 400 `invalid_query` here (ML1b), not the generic 422.
    const rawLimit = params.get('limit');
    const limit = rawLimit === null ? 50 : /^\d+$/.test(rawLimit) ? Number(rawLimit) : 0;
    if (limit < 1 || limit > 200)
      return problem(400, 'invalid_query', 'limit must be from 1 to 200');
    if (params.get('all') === 'true' && auth.user.role !== 'admin')
      return problem(403, 'forbidden', 'Only administrators list every sender');
    const everyone = params.get('all') === 'true';
    const raw = params.get('cursor');
    const decoded = raw === null ? undefined : decodeCursor(raw);
    let cursor: { at: string; id: string } | undefined;
    if (raw !== null) {
      if (!(
        object(decoded) &&
        typeof decoded['at'] === 'string' &&
        typeof decoded['id'] === 'string'
      ))
        return problem(400, 'invalid_query', 'Invalid cursor');
      cursor = { at: decoded['at'], id: decoded['id'] };
    }
    const sourceKind = params.get('source_kind');
    const sourceRef = params.get('source_ref');
    const rows = mockMail.sends
      .filter((s) => everyone || s.userId === auth.user.user.id)
      .map((s) => s.request)
      .filter(
        (s) =>
          (sourceKind === null || s.source_ref?.kind === sourceKind) &&
          (sourceRef === null || s.source_ref?.ref === sourceRef),
      )
      .sort((a, b) => b.created_at.localeCompare(a.created_at) || b.id.localeCompare(a.id))
      .filter((s) => cursor === undefined || after(s, cursor));
    const items = rows.slice(0, limit);
    const last = items.at(-1);
    const out: OutreachSendList = {
      items,
      next_cursor:
        rows.length > limit && last ? encodeCursor({ at: last.created_at, id: last.id }) : null,
    };
    return HttpResponse.json(out, { headers: noStore });
  }),

  http.get('/api/v1/outreach/messages/:id', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const found = mockMail.sends.find(
      (s) => s.userId === auth.user.user.id && s.request.id === String(params['id']),
    );
    return found
      ? HttpResponse.json(found.request, { headers: noStore })
      : problem(404, 'not_found', 'Send request not found');
  }),

  // Agent drafts (ML1b): the review queue shows them as proposals; no screen reads these two, so
  // the mock holds no drafts of its own (an empty page, a 404 on a key).
  http.get('/api/v1/outreach/drafts', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = listParams(request, ['status', 'cursor', 'limit']);
    if (params instanceof Response) return params;
    const out: OutreachDraftList = { items: [], next_cursor: null };
    return HttpResponse.json(out, { headers: noStore });
  }),
  http.get('/api/v1/outreach/drafts/:key', () => problem(404, 'not_found', 'Draft not found')),
];
