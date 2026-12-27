import type { Proposal } from '@/shell/review/api';
import { describe, expect, it } from 'vitest';
import { resetMockIntegrations } from './integrations';
import { resetMockMail, setMockSendOutcome } from './mail';
import { mockReview, resetMockReview, seedMockMailProposals } from './review';
import { startMockSession } from './state';
import { mockServer, request, tom } from './test-helpers';

mockServer(() => {
  resetMockIntegrations();
  resetMockMail();
  resetMockReview();
  seedMockMailProposals();
});
const get = async (key: string): Promise<Proposal> =>
  (await request(`review/proposals/${key}`)).json() as Promise<Proposal>;
/** Maya's Google connection, made the way the person does (her persona has email on). */
const connectGoogle = () =>
  request('integrations/connections:connect', 'POST', { provider: 'google', scope_kind: 'user' });
const approve = (key: string, body: unknown = {}, version = 1) =>
  request(`review/proposals/${key}:approve`, 'POST', body, { 'If-Match': `"${String(version)}"` });

describe('review mock: outreach.send (ML2)', () => {
  it('seeds a pending email draft and one that failed with an unknown outcome, idempotently', async () => {
    seedMockMailProposals();
    expect(await get('PC-48')).toMatchObject({
      kind: 'outreach.send',
      class: 'outbound_action',
      state: 'pending',
      proposer: { type: 'agent', agent: { kind: 'loop_run', ref: 'L-9/run-14' } },
      diff: {
        channel: 'email',
        sender: { address: 'maya@wrapt.example' },
        subject: 'Two weeks after your Commit Notes review',
        recipients: ['Ravi Menon <ravi.menon@commitnotes.example>'],
      },
    });
    expect(await get('PC-49')).toMatchObject({
      state: 'failed',
      error: { code: 'outcome_unknown' },
    });
  });

  it('approves with the edits of to, cc, subject and text, and shows what was sent', async () => {
    await connectGoogle();
    const response = await approve('PC-48', {
      edits: {
        to: ['ravi.menon@commitnotes.example'],
        cc: ['sofia@wrapt.example'],
        subject: 'A shorter subject',
        text: 'Hi Ravi, a short note.',
      },
    });
    expect(response.status).toBe(200);
    const sent = await get('PC-48');
    expect(sent.state).toBe('applied');
    expect(sent.diff).toMatchObject({
      subject: 'A shorter subject',
      cc: ['sofia@wrapt.example'],
      text: 'Hi Ravi, a short note.',
    });
  });

  it('refuses an edit that empties the recipients or the subject', async () => {
    await connectGoogle();
    expect((await approve('PC-48', { edits: { to: [] } })).status).toBe(422);
    expect((await approve('PC-48', { edits: { subject: ' ' } })).status).toBe(422);
    expect((await get('PC-48')).state).toBe('pending');
  });

  it('answers 409 mail_not_enabled without a Google connection of the approver, so it stays pending', async () => {
    const response = await approve('PC-48');
    expect(response.status).toBe(409);
    expect(await response.json()).toMatchObject({ code: 'conflict', reason: 'mail_not_enabled' });
    expect(mockReview.items.get('PC-48')).toMatchObject({ state: 'pending', version: 1 });
  });

  it('answers 409 mail_not_enabled and keeps the proposal pending when the approver lacks gmail.send', async () => {
    mockReview.items.get('PC-48')?.reviewers.push(tom);
    startMockSession(tom);
    await request('integrations/connections:connect', 'POST', {
      provider: 'google',
      scope_kind: 'user',
    });
    const response = await approve('PC-48');
    expect(response.status).toBe(409);
    expect(await response.json()).toMatchObject({ code: 'conflict', reason: 'mail_not_enabled' });
    expect(mockReview.items.get('PC-48')).toMatchObject({ state: 'pending', version: 1 });
  });

  it('ends failed with outcome_unknown when Gmail does not answer', async () => {
    await connectGoogle();
    setMockSendOutcome('unknown_outcome');
    expect((await approve('PC-48')).status).toBe(200);
    expect(await get('PC-48')).toMatchObject({
      state: 'failed',
      error: { code: 'outcome_unknown' },
    });
  });

  it('answers 409 retry_refused to a Retry of a send whose outcome is unknown', async () => {
    const response = await request(
      'review/proposals/PC-49:retry',
      'POST',
      {},
      { 'If-Match': '"1"' },
    );
    expect(response.status).toBe(409);
    expect(await response.json()).toMatchObject({ code: 'conflict', reason: 'retry_refused' });
  });
});
