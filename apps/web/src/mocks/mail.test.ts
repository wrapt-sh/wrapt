import { describe, expect, it } from 'vitest';
import { mockCampaigns, resetMockCampaigns } from './campaigns';
import { resetMockCrm } from './crm';
import { resetMockIntegrations, setMockEmailGrant } from './integrations';
import { mockMail, resetMockMail, setMockSendOutcome } from './mail';
import { setMockEmailStep } from './onboarding';
import { startMockSession } from './state';
import { gwen, maya, mockServer, request, required, tom } from './test-helpers';

mockServer(() => {
  resetMockIntegrations();
  resetMockMail();
  resetMockCrm();
  resetMockCampaigns();
});

interface Send {
  id: string;
  status: string;
  to: string[];
  cc: string[];
  subject: string;
  error_code?: string;
  sender: { name: string; address: string };
  source_ref?: { kind: string; ref?: string };
  subject_refs: string[];
  created_at: string;
  sent_at?: string;
}
interface SendPage {
  items: Send[];
  next_cursor?: string | null;
}
interface Problem {
  code: string;
  status: number;
  reason?: string;
  completed_status?: number;
  errors?: { pointer: string; code: string }[];
}
interface Conn {
  id: string;
  provider: string;
  status: string;
  granted_scopes: string[];
}
const PARTNER_X = '0192f3c0-0000-7000-8000-00000000000a';
const GMAIL = 'https://www.googleapis.com/auth/gmail.send';

const post = (path: string, body: unknown) => request(path, 'POST', body);
const connectGoogle = (extra: Record<string, unknown> = {}) =>
  post('integrations/connections:connect', { provider: 'google', scope_kind: 'user', ...extra });
const connections = async () =>
  (await (await request('integrations/connections')).json()) as Conn[];
const newKey = () => `key-${Math.random().toString(36).slice(2)}`;
const message = (over: Record<string, unknown> = {}) => ({
  to: ['jonas@kestrel-robotics.example'],
  cc: [],
  subject: 'Next steps',
  body_md: 'Hi **Jonas**',
  subject_refs: ['C-1'],
  ...over,
});
const sendWith = (key: string, body: unknown) =>
  request('outreach/messages', 'POST', body, { 'Idempotency-Key': key });
const send = (over: Record<string, unknown> = {}) => sendWith(newKey(), message(over));
const list = async (query = '') =>
  (await (await request(`outreach/messages${query}`)).json()) as SendPage;
const problemOf = async (res: Response) => (await res.json()) as Problem;

describe('mock outreach: sending', () => {
  it('answers 409 mail_not_enabled while the person has no Google connection', async () => {
    const res = await send();
    expect(res.status).toBe(409);
    expect(await problemOf(res)).toMatchObject({
      code: 'conflict',
      reason: 'mail_not_enabled',
      status: 409,
    });
    expect(mockMail.accepted).toBe(0);
  });

  it('sends once the persona that has email on connects Google', async () => {
    await connectGoogle();
    const google = required((await connections()).find((c) => c.provider === 'google'));
    expect(google.granted_scopes).toContain(GMAIL);
    const res = await send();
    expect(res.status).toBe(201);
    expect(await res.json()).toMatchObject({
      status: 'sent',
      to: ['jonas@kestrel-robotics.example'],
      subject: 'Next steps',
      sender: { name: 'Maya Lind', address: 'maya@wrapt.example' },
    });
  });

  it('refuses a persona whose Google connection lacks gmail.send, until it reconnects with the email feature', async () => {
    startMockSession(tom);
    await connectGoogle();
    const google = required((await connections()).find((c) => c.provider === 'google'));
    expect(google.granted_scopes).not.toContain(GMAIL);
    expect((await send()).status).toBe(409);
    const reconnect = await post(`integrations/connections/${google.id}:connect`, {
      features: ['email'],
    });
    expect(reconnect.status).toBe(202);
    expect(
      required((await connections()).find((c) => c.id === google.id)).granted_scopes,
    ).toContain(GMAIL);
    expect((await send()).status).toBe(201);
  });

  it('grants gmail.send on a first connect with features email, and honours the per-user toggle', async () => {
    startMockSession(tom);
    await connectGoogle({ features: ['email'] });
    expect(
      required((await connections()).find((c) => c.provider === 'google')).granted_scopes,
    ).toContain(GMAIL);
    startMockSession(gwen);
    setMockEmailGrant(gwen, true);
    await connectGoogle();
    expect(
      required((await connections()).find((c) => c.provider === 'google')).granted_scopes,
    ).toContain(GMAIL);
  });

  it('is idempotent on the Idempotency-Key header: a same-session replay is the platform 409 conflict, never a 200', async () => {
    await connectGoogle();
    const body = message();
    const first = await sendWith('one-click', body);
    expect(first.status).toBe(201);
    const second = await sendWith('one-click', body);
    expect(second.status).toBe(409);
    const refused = await problemOf(second);
    expect(refused).toMatchObject({ code: 'conflict', completed_status: 201 });
    expect(refused.reason).toBeUndefined();
    expect(mockMail.accepted).toBe(1);
    expect(
      (await list('?source_kind=crm_company&source_ref=C-1')).items.filter(
        (s) => s.subject === 'Next steps',
      ),
    ).toHaveLength(0);
  });

  it('refuses a reused key on another message with 422 idempotency_key_reused and stores nothing', async () => {
    await connectGoogle();
    await sendWith('spent', message());
    const res = await sendWith('spent', message({ subject: 'Something else' }));
    expect(res.status).toBe(422);
    expect(await problemOf(res)).toMatchObject({
      code: 'idempotency_key_reused',
      reason: 'idempotency_key_reused',
    });
    expect(mockMail.accepted).toBe(1);
  });

  it('does not take the key from the body', async () => {
    await connectGoogle();
    const res = await post('outreach/messages', { ...message(), idempotency_key: 'in-body' });
    expect(res.status).toBe(422);
    expect(mockMail.accepted).toBe(0);
  });

  it.each([
    ['a bad Cc address', { cc: ['not-an-address'] }, '/cc/0', 'invalid_recipient'],
    ['a bad To address', { to: ['nobody'] }, '/to/0', 'invalid_recipient'],
    ['no recipient (ML1b: the closed code set)', { to: [] }, '/to', 'too_many_recipients'],
    ['an empty subject', { subject: '   ' }, '/subject', 'required'],
    ['a 201-character subject', { subject: 'x'.repeat(201) }, '/subject', 'subject_too_long'],
    [
      'a subject with a line break',
      { subject: 'Hi\r\nBcc: x@y.example' },
      '/subject',
      'header_injection',
    ],
    ['a body over 100 KB', { body_md: 'x'.repeat(100 * 1024 + 1) }, '/body_md', 'body_too_large'],
    [
      'an address with a line break',
      { to: ['a@b.example\r\nBcc: c@d.example'] },
      '/to/0',
      'header_injection',
    ],
    [
      '21 recipients',
      { to: Array.from({ length: 21 }, (_, i) => `p${String(i)}@x.example`) },
      '/to',
      'too_many_recipients',
    ],
    [
      'an unknown source',
      { source_ref: { kind: 'carrier_pigeon', ref: 'x' } },
      '/source_ref',
      'source_forbidden',
    ],
    [
      'a malformed source ref',
      { source_ref: { kind: 'crm_person', ref: 'person-12' } },
      '/source_ref',
      'source_forbidden',
    ],
    ['a malformed subject ref', { subject_refs: ['12'] }, '/subject_refs', 'source_forbidden'],
  ])('answers 422 with the field and code for %s', async (_name, over, pointer, code) => {
    await connectGoogle();
    const res = await send(over);
    expect(res.status).toBe(422);
    const problem = await problemOf(res);
    expect(problem.code).toBe('validation');
    expect(problem.errors).toContainEqual(expect.objectContaining({ pointer, code }));
    expect(mockMail.accepted).toBe(0);
  });

  it('checks validation before it checks the scope', async () => {
    expect((await send({ subject: '' })).status).toBe(422);
  });

  it('refuses a guest with 403 forbidden, reason principal_not_allowed', async () => {
    startMockSession(gwen);
    const res = await send();
    expect(res.status).toBe(403);
    expect(await problemOf(res)).toMatchObject({
      code: 'forbidden',
      reason: 'principal_not_allowed',
    });
  });

  it('ends a send as failed with unknown_outcome when the answer was lost', async () => {
    await connectGoogle();
    setMockSendOutcome('unknown_outcome');
    const sent = (await (await send()).json()) as Send;
    expect(sent).toMatchObject({ status: 'failed', error_code: 'unknown_outcome' });
    expect(sent.sent_at).toBeUndefined();
  });

  it('ends a provider refusal as failed with provider_rejected, still 201', async () => {
    await connectGoogle();
    setMockSendOutcome('failed');
    const res = await send();
    expect(res.status).toBe(201);
    expect(await res.json()).toMatchObject({ status: 'failed', error_code: 'provider_rejected' });
  });
});

describe('mock outreach: the Sent list', () => {
  it('lists the caller’s own sends only, newest first', async () => {
    const mine = await list();
    expect(mine.items.map((s) => s.subject)).toEqual([
      'Intro to the trial workspace',
      'Kestrel Robotics: next steps after the intro call',
    ]);
    startMockSession(tom);
    expect((await list()).items.map((s) => s.subject)).toEqual([
      'Follow-up on the platform review',
    ]);
    startMockSession(gwen);
    expect((await list()).items).toEqual([]);
  });

  it('filters by source_kind and source_ref', async () => {
    await connectGoogle();
    await send({
      subject: 'From a partner',
      subject_refs: ['C-2'],
      source_ref: { kind: 'campaign_partner', ref: PARTNER_X },
    });
    expect(
      (await list('?source_kind=crm_company&source_ref=C-2')).items.map((s) => s.subject),
    ).toEqual(['Intro to the trial workspace']);
    expect(
      (await list(`?source_kind=campaign_partner&source_ref=${PARTNER_X}`)).items.map(
        (s) => s.subject,
      ),
    ).toEqual(['From a partner']);
    expect((await list('?source_kind=crm_person&source_ref=P-9')).items).toEqual([]);
  });

  it('pages with a keyset cursor', async () => {
    await connectGoogle();
    for (let i = 1; i <= 3; i += 1) await send({ subject: `Mail ${String(i)}` });
    const first = await list('?limit=2');
    expect(first.items.map((s) => s.subject)).toEqual(['Mail 3', 'Mail 2']);
    expect(first.next_cursor).toBeTruthy();
    const second = await list(`?limit=2&cursor=${required(first.next_cursor)}`);
    expect(second.items.map((s) => s.subject)).toEqual(['Mail 1', 'Intro to the trial workspace']);
    const third = await list(`?limit=2&cursor=${required(second.next_cursor)}`);
    expect(third.items.map((s) => s.subject)).toEqual([
      'Kestrel Robotics: next steps after the intro call',
    ]);
    expect(third.next_cursor ?? null).toBeNull();
  });

  it('answers 400 invalid_query to a bad cursor or limit (ML1b), 422 to an unknown parameter', async () => {
    const cursor = await request('outreach/messages?cursor=@@@');
    expect(cursor.status).toBe(400);
    expect(await problemOf(cursor)).toMatchObject({ code: 'invalid_query' });
    expect((await request('outreach/messages?limit=0')).status).toBe(400);
    expect((await request('outreach/messages?body=1')).status).toBe(422);
  });
});

describe('mock outreach: what a send leaves behind', () => {
  it('adds an email.sent item to the CRM timeline of the company, with the sender and no body', async () => {
    await connectGoogle();
    await send({ subject: 'Timeline check' });
    // `email.sent` shows in the unfiltered timeline only: the server has no `email` kinds group.
    expect((await request('companies/C-1/timeline?kinds=email')).status).toBe(422);
    const timeline = (await (await request('companies/C-1/timeline')).json()) as {
      items: { kind: string; source_module: string; payload: Record<string, unknown> }[];
    };
    const emails = timeline.items.filter((i) => i.kind === 'email.sent');
    expect(emails).toHaveLength(1);
    const item = required(emails[0]);
    expect(item.kind).toBe('email.sent');
    expect(item.payload).toEqual({
      sender: { user_key: maya, name: 'Maya Lind' },
      subject: 'Timeline check',
      to_names: ['Jonas Weber'],
      cc_names: [],
      source: { kind: 'hand' },
    });
    expect(JSON.stringify(item)).not.toContain('Hi **Jonas**');
  });

  it('writes no timeline item for a failed send or an unmatched one', async () => {
    await connectGoogle();
    setMockSendOutcome('failed');
    await send({ subject: 'Fails' });
    setMockSendOutcome('sent');
    await send({ subject: 'Nobody', to: ['x@unknown.example'], subject_refs: [] });
    const timeline = (await (await request('companies/C-1/timeline')).json()) as {
      items: { kind: string }[];
    };
    expect(timeline.items.filter((i) => i.kind === 'email.sent')).toEqual([]);
  });

  it('adds a mail_sent event to the partner it was sent from', async () => {
    await connectGoogle();
    const campaign = required([...mockCampaigns.items.values()].find((c) => c.partners.length > 0));
    const partner = required(campaign.partners[0]);
    const before = partner.events.length;
    await send({
      subject: 'Partner follow-up',
      source_ref: { kind: 'campaign_partner', ref: partner.id },
      subject_refs: [],
    });
    expect(partner.events.length).toBe(before + 1);
    expect(partner.events.at(-1)).toMatchObject({ kind: 'mail_sent', detail: 'Partner follow-up' });
  });

  it('puts the partner UUID and its MC- campaign key in the CRM item source', async () => {
    await connectGoogle();
    const campaign = required([...mockCampaigns.items.values()].find((c) => c.partners.length > 0));
    const partner = required(campaign.partners[0]);
    await send({
      subject: 'Partner source',
      source_ref: { kind: 'campaign_partner', ref: partner.id },
      subject_refs: ['C-1'],
    });
    const timeline = (await (await request('companies/C-1/timeline')).json()) as {
      items: { kind: string; payload: { source: unknown } }[];
    };
    const item = required(timeline.items.find((i) => i.kind === 'email.sent'));
    expect(item.payload.source).toEqual({
      kind: 'campaign_partner',
      ref: partner.id,
      campaign_ref: campaign.key,
    });
  });
});

describe('mock onboarding: the optional email step', () => {
  const steps = async () =>
    (
      (await (await request('onboarding')).json()) as {
        steps: { id: string; required: boolean; status: string }[];
      }
    ).steps;

  it('is listed by default, and hidden when the fake is told so', async () => {
    expect((await steps()).map((s) => s.id)).toContain('email');
    setMockEmailStep(false);
    expect((await steps()).map((s) => s.id)).not.toContain('email');
  });

  it('is listed after Google, optional, and follows the scope', async () => {
    expect((await steps()).map((s) => [s.id, s.required, s.status]).slice(0, 3)).toEqual([
      ['google', true, 'todo'],
      ['email', false, 'todo'],
      ['acme', true, 'todo'],
    ]);
    await connectGoogle();
    expect(required((await steps()).find((s) => s.id === 'email')).status).toBe('connected');
    startMockSession(tom);
    await connectGoogle();
    expect(required((await steps()).find((s) => s.id === 'email')).status).toBe('todo');
  });
});
