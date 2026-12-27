import { cleanup, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { beforeEach, describe, expect, it } from 'vitest';
import { resetMockIntegrations } from '@/mocks/integrations';
import { resetMockMail } from '@/mocks/mail';
import { seedMockMailProposals } from '@/mocks/review';
import { startMockSession } from '@/mocks/state';
import { MOCK_USERS } from '@/mocks/fixtures';
import { saveReviewEdit } from '@/shell/mail/draftStore';
import { inboxServer } from '@/test/inbox-app';
import { posts, proposal, renderDetail, setupReviewTests } from './detail-test-support';

setupReviewTests();
beforeEach(async () => {
  sessionStorage.clear();
  resetMockIntegrations();
  resetMockMail();
  seedMockMailProposals();
  await connectGoogle(0);
});

/** The persona's own Google connection, made as the person does (Maya's grants gmail.send, Tom's does not). */
async function connectGoogle(persona: number) {
  const user = MOCK_USERS[persona]?.user;
  if (!user) throw new Error('Unknown persona');
  const session = startMockSession(user.id);
  await fetch('/api/v1/integrations/connections:connect', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': session.csrfToken },
    body: JSON.stringify({ provider: 'google', scope_kind: 'user' }),
  });
}

const card = () => screen.findByRole('region', { name: 'Send email to Ravi Menon' });
const dialog = () => within(screen.getByRole('dialog'));
const MAIL_NOT_ENABLED = () =>
  HttpResponse.json(
    {
      type: 'https://wrapt.example/problems/conflict',
      title: 'Email is not enabled',
      status: 409,
      code: 'conflict',
      reason: 'mail_not_enabled',
    },
    { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
  );
/** Tom is a reviewer of the draft; his Google connection has no gmail.send. */
const asTom = () => {
  proposal('PC-48').reviewers.push(proposal('PC-48').created_by);
};

/** The approver (Maya) is also who the draft is for, so she may edit it (ADR-0110 section 11 M3). */
const asMaya = () => {
  const p = proposal('PC-48');
  const maya = MOCK_USERS[0]?.user.id;
  if (!maya) throw new Error('Unknown persona');
  p.created_by = maya;
  if (p.proposer.type === 'agent' || p.proposer.type === 'user') p.proposer.user_id = maya;
};

describe('review card for outreach.send (ML2)', () => {
  it('shows who drafted it, From the approver, To, Cc, Subject and the text as Markdown', async () => {
    await renderDetail('PC-48');
    const c = within(await card());
    expect(c.getByRole('heading', { name: 'Send email to Ravi Menon' })).toBeTruthy();
    expect(c.getByText('outbound_action')).toBeTruthy();
    expect(c.getByText('Needs review')).toBeTruthy();
    expect(c.getByText(/Drafted by/)).toBeTruthy();
    expect(await c.findByText(/on behalf of/)).toBeTruthy();
    expect(c.getByText('maya@wrapt.example')).toBeTruthy();
    expect(c.getByText('· you, the person who approves')).toBeTruthy();
    expect(c.getByText('ravi.menon@commitnotes.example')).toBeTruthy();
    expect(c.getByText('Two weeks after your Commit Notes review')).toBeTruthy();
    expect((await c.findByText('22 signups')).tagName).toBe('STRONG');
    expect(
      await c.findByText(/The email goes from your Gmail, not from Tom's\. No tracking\./),
    ).toBeTruthy();
    const actions = within(screen.getByRole('group', { name: 'Proposal actions' }));
    // Maya is an alternate approver here (the draft is Tom's): she sends or rejects, she cannot edit.
    expect(actions.getAllByRole('button').map((b) => b.textContent)).toEqual([
      'Send from my Gmail',
      'Reject',
    ]);
    expect(screen.queryByRole('button', { name: 'Edit' })).toBeNull();
  });

  it('offers Edit, and the e shortcut, only to the person the draft is on behalf of', async () => {
    asMaya();
    await renderDetail('PC-48');
    expect(await screen.findByRole('button', { name: 'Edit' })).toBeTruthy();
  });

  it('does not open the editor on the e shortcut for an alternate approver', async () => {
    await renderDetail('PC-48');
    await screen.findByRole('button', { name: 'Send from my Gmail' });
    await userEvent.keyboard('e');
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('offers Reconnect inside the editor and keeps the edit across the redirect', async () => {
    asTom();
    await connectGoogle(1);
    await renderDetail('PC-48', 1);
    await userEvent.click(await screen.findByRole('button', { name: 'Edit' }));
    fireEvent.change(dialog().getByRole('textbox', { name: 'Subject' }), {
      target: { value: 'Edited before reconnecting' },
    });
    expect(dialog().getByRole('button', { name: 'Reconnect Google to enable email' })).toBeTruthy();
    expect(dialog().queryByRole('button', { name: 'Send from my Gmail' })).toBeNull();
    saveReviewEdit('PC-48', {
      version: proposal('PC-48').version,
      mail: { to: 'a@x.example', cc: '', subject: 'Edited before reconnecting', text: 'Kept text' },
      note: '',
    });
    cleanup();
    await renderDetail('PC-48', 1);
    expect(await screen.findByRole('dialog')).toBeTruthy();
    expect(dialog().getByRole('textbox', { name: 'Subject' })).toHaveValue(
      'Edited before reconnecting',
    );
    expect(dialog().getByRole('textbox', { name: 'Message' })).toHaveValue('Kept text');
  });

  it('shows the reconnect prompt instead of From when the preview has no sender', async () => {
    const p = proposal('PC-48');
    if (p.diff?.class === 'outbound_action') p.diff.sender = null;
    await renderDetail('PC-48');
    const c = within(await card());
    expect(c.getByText(/Not available: email is not enabled/)).toBeTruthy();
    expect(c.queryByText('maya@wrapt.example')).toBeNull();
  });

  it('shows raw HTML in the text as text', async () => {
    const p = proposal('PC-48');
    if (p.diff?.class === 'outbound_action') p.diff.text = 'Hi <script>alert(1)</script> there';
    await renderDetail('PC-48');
    const c = within(await card());
    expect(await c.findByText(/<script>alert\(1\)<\/script>/)).toBeTruthy();
    expect(document.querySelector('script[src], script:not([type])')).toBeNull();
  });

  it('sends from the approver Gmail with Approve and shows the sent state', async () => {
    await renderDetail('PC-48');
    await userEvent.click(await screen.findByRole('button', { name: 'Send from my Gmail' }));
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]).toMatchObject({ path: '/api/v1/review/proposals/PC-48:approve', body: {} });
    await within(await card()).findByText('Sent from your Gmail');
  });

  it('replaces Send with the reconnect prompt when email is not enabled, keeping Edit and Reject', async () => {
    asTom();
    await connectGoogle(1);
    await renderDetail('PC-48', 1);
    const reconnect = await screen.findByRole('button', {
      name: 'Reconnect Google to enable email',
    });
    expect(reconnect).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Send from my Gmail' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Edit' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Reject' })).toBeTruthy();
    expect(screen.getByText(/Email is not enabled on your Google connection\./)).toBeTruthy();
    expect(screen.getByText(/Nothing is lost: the draft stays open here/)).toBeTruthy();
  });

  it('keeps the proposal open on 409 mail_not_enabled and shows the same prompt, no failure panel', async () => {
    inboxServer.use(http.post('/api/v1/review/proposals/PC-48\\:approve', MAIL_NOT_ENABLED));
    await renderDetail('PC-48');
    await userEvent.click(await screen.findByRole('button', { name: 'Send from my Gmail' }));
    await screen.findByRole('button', { name: 'Reconnect Google to enable email' });
    expect(screen.getByText(/Nothing is lost: the draft stays open here/)).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Send from my Gmail' })).toBeNull();
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.queryByText('Could not apply')).toBeNull();
    expect(proposal('PC-48').state).toBe('pending');
    expect(screen.getByRole('button', { name: 'Reject' })).toBeTruthy();
  });

  it('edits to, cc, subject and text through the edit-and-approve path', async () => {
    asMaya();
    await renderDetail('PC-48');
    await userEvent.click(await screen.findByRole('button', { name: 'Edit' }));
    fireEvent.change(dialog().getByRole('textbox', { name: 'To' }), {
      target: { value: 'ravi.menon@commitnotes.example, lena@commitnotes.example' },
    });
    fireEvent.change(dialog().getByRole('textbox', { name: 'Cc' }), {
      target: { value: 'sofia@wrapt.example' },
    });
    fireEvent.change(dialog().getByRole('textbox', { name: 'Subject' }), {
      target: { value: 'Following up' },
    });
    fireEvent.change(dialog().getByRole('textbox', { name: 'Message' }), {
      target: { value: 'Short note.' },
    });
    await userEvent.click(dialog().getByRole('button', { name: 'Send from my Gmail' }));
    await waitFor(
      () => {
        expect(posts()).toHaveLength(1);
      },
      { timeout: 10_000 },
    );
    expect(posts()[0]?.path).toBe('/api/v1/review/proposals/PC-48:approve');
    expect(posts()[0]?.body).toEqual({
      edits: {
        to: ['ravi.menon@commitnotes.example', 'lena@commitnotes.example'],
        cc: ['sofia@wrapt.example'],
        subject: 'Following up',
        text: 'Short note.',
      },
    });
    // The edit replaced the first recipient (a bare address), so the heading names that address.
    const edited = await screen.findByRole('region', {
      name: 'Send email to ravi.menon@commitnotes.example',
    });
    await within(edited).findByText('Sent from your Gmail');
  }, 30_000);

  it('refuses an invalid address in the edit before anything is sent', async () => {
    asMaya();
    await renderDetail('PC-48');
    await userEvent.click(await screen.findByRole('button', { name: 'Edit' }));
    fireEvent.change(dialog().getByRole('textbox', { name: 'To' }), {
      target: { value: 'not-an-address' },
    });
    expect(dialog().getByRole('button', { name: 'Send from my Gmail' })).toBeDisabled();
    expect(posts()).toHaveLength(0);
  });

  it('offers no Retry after outcome_unknown and says to check the Sent folder', async () => {
    await renderDetail('PC-49');
    await screen.findByText('Check your Sent folder before sending again.');
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
    expect(screen.queryByRole('group', { name: 'Proposal actions' })).toBeNull();
  });

  it("marks the drafting agent: the loop glyph for a loop, the agent's logo for a known thread agent, and no logo otherwise", async () => {
    await renderDetail('PC-48');
    expect(within(await card()).getByRole('img', { name: 'Loop' })).toBeTruthy();
    cleanup();
    const p = proposal('PC-48');
    if (p.proposer.type !== 'agent') throw new Error('Expected an agent');
    p.proposer.agent = {
      ...p.proposer.agent,
      kind: 'thread',
      ref: 'TH-4',
      provider: 'claude_code',
    };
    await renderDetail('PC-48');
    expect(within(await card()).getByRole('img', { name: 'Claude Code' })).toBeTruthy();
    cleanup();
    p.proposer.agent = { ...p.proposer.agent, provider: 'unknown' };
    await renderDetail('PC-48');
    const c = within(await card());
    expect(c.getByRole('img', { name: 'Agent' })).toHaveAttribute('data-agent', 'fallback');
    expect(c.queryByRole('img', { name: 'Claude Code' })).toBeNull();
  });

  it('leaves other outbound previews unchanged', async () => {
    await renderDetail('PC-8');
    await screen.findByRole('region', { name: 'Outbound preview' });
    expect(screen.queryByRole('button', { name: 'Send from my Gmail' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Approve' })).toBeTruthy();
  });
});
