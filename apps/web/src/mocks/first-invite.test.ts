import type { AiPayerView, FirstInviteChecklist } from '@wrapt/api-client/platform';
import { describe, expect, it } from 'vitest';
import { setMockFirstInvite } from './first-invite';
import { endMockSession, mockState, startMockSession } from './state';
import { maya, mockServer, request, tom } from './test-helpers';

mockServer(() => undefined);

const checklist = async () =>
  (await (await request('admin/first-invite')).json()) as FirstInviteChecklist;
const payer = async () => (await (await request('admin/ai-payer')).json()) as AiPayerView;
const patch = (body: unknown) => request('admin/ai-payer', 'PATCH', body);
const create = () =>
  request('admin/invites', 'POST', { emails: ['ada@wrapt.example'], role: 'member' });

describe('first-invite mock (OV5d)', () => {
  it('is done by default, so the invite form is the plain one', async () => {
    startMockSession(maya);
    expect((await checklist()).phase).toBe('done');
    expect((await create()).status).toBe(200);
  });

  it('lists the six items, four required (runners shows but never blocks), and is not ready until each is done', async () => {
    startMockSession(maya);
    setMockFirstInvite({ phase: 'pending' });
    const view = await checklist();
    expect(view.items.map((i) => i.id)).toEqual([
      'account',
      'address',
      'signin',
      'runners',
      'ai',
      'mail',
    ]);
    expect(view.items.filter((i) => i.required)).toHaveLength(4);
    expect(view.ready).toBe(false);
    expect(view.items.find((i) => i.id === 'address')?.state).toBe('blocked');
  });

  it('refuses the first invite with the blocking items, then lets it through when ready', async () => {
    startMockSession(maya);
    setMockFirstInvite({ phase: 'pending' });
    const refused = await create();
    expect(refused.status).toBe(409);
    const body = (await refused.json()) as { code: string; items: { id: string }[] };
    expect(body.code).toBe('first_invite_checklist_incomplete');
    expect(body.items.map((i) => i.id)).toEqual(['address', 'signin', 'ai']);
    setMockFirstInvite({
      address: true,
      signin: true,
      runners: true,
      payer: { choice: 'company_account', chosenBy: 'Maya Lind', chosenAt: '2026-12-02T10:42:00Z' },
    });
    expect((await create()).status).toBe(200);
    expect((await checklist()).phase).toBe('done');
  });

  it('answers administrators only', async () => {
    startMockSession(tom);
    expect((await request('admin/first-invite')).status).toBe(403);
    expect((await request('admin/ai-payer')).status).toBe(403);
  });

  it('records who pays with the first pooled acceptance, by name', async () => {
    startMockSession(maya);
    expect((await payer()).choice).toBeNull();
    expect((await patch({ choice: 'pooled_seats' })).status).toBe(422);
    const saved = await patch({
      choice: 'pooled_seats',
      acceptance: { note: 'Accepted', reference: 'first-invite checklist' },
    });
    expect(saved.status).toBe(200);
    const view = (await saved.json()) as AiPayerView;
    expect(view.choice).toBe('pooled_seats');
    expect(view.chosen_by).toBe('Maya Lind');
    // The acceptance is recorded once: a later switch back needs none.
    expect((await patch({ choice: 'company_account' })).status).toBe(200);
    expect((await patch({ choice: 'pooled_seats' })).status).toBe(200);
  });

  it('asks for a recent sign-in before recording the first acceptance', async () => {
    startMockSession(maya);
    mockState.stepUpRequired = true;
    const res = await patch({
      choice: 'pooled_seats',
      acceptance: { note: 'Accepted', reference: 'first-invite checklist' },
    });
    expect(res.status).toBe(403);
  });

  it('refuses bring-your-own and a company account without a seat, with their reasons', async () => {
    startMockSession(maya);
    setMockFirstInvite({ companySeat: false });
    const byo = await patch({ choice: 'bring_your_own' });
    expect(byo.status).toBe(409);
    expect(((await byo.json()) as { code: string }).code).toBe('not_available_yet');
    const company = await patch({ choice: 'company_account' });
    expect(company.status).toBe(409);
    expect(((await company.json()) as { code: string }).code).toBe('no_organization_seat');
    const options = (await payer()).options;
    expect(options.find((o) => o.choice === 'bring_your_own')?.selectable).toBe(false);
    expect(options.find((o) => o.choice === 'company_account')?.selectable).toBe(false);
    endMockSession();
  });
});
