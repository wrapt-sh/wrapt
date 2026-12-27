import type {
  AiPayerChoice,
  AiPayerView,
  FirstInviteChecklist,
  FirstInviteItem,
} from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { mockLocalMode } from './auth';
import { findMockUser } from './fixtures';
import { authenticate, authenticateUnsafe, jsonBody, problem, roleOf, type Authed } from './http';
import { mockState, type MockSession } from './state';
import type { MockFirstInviteState } from './first-invite-fixtures';

/*
 * The mock of `GET /admin/first-invite` and `GET`/`PATCH /admin/ai-payer` (OV5d, ADR-0125 section
 * 7). The default phase is `done`, so every other screen and test sees the plain Invite people
 * form; a test calls `setMockFirstInvite({ phase: 'pending' })` and the visual specs set
 * `localStorage['wrapt.mock.firstInvite'] = 'pending'`. Names, never ids, in every answer.
 */

const noStore = { 'Cache-Control': 'no-store' };
const WHO_BYO = 'Coming later: people cannot add their own AI accounts yet.';
const WHO_COMPANY =
  'Add an organization seat to the pool first (Admin > Pool, sharing: organization seat).';
const ACCEPT_REFERENCE_MISSING = 'Tick the acceptance to choose pooled seats.';

/** Tests and mocks: changes what the checklist and who pays answer. */
export function setMockFirstInvite(change: Partial<MockFirstInviteState>): void {
  Object.assign(mockState.firstInvite, change);
}

function scenario(): 'pending' | 'done' {
  try {
    return localStorage.getItem('wrapt.mock.firstInvite') === 'pending' ? 'pending' : 'done';
  } catch {
    return 'done';
  }
}

/** Whether the first invite is still ahead. */
export function firstInvitePending(): boolean {
  return (mockState.firstInvite.phase ?? scenario()) === 'pending';
}

/** The first invite was made: the checklist never comes back. */
export function markFirstInviteMade(): void {
  mockState.firstInvite.phase = 'done';
}

function item(
  fields: Pick<FirstInviteItem, 'id' | 'required' | 'state' | 'detail'> & Partial<FirstInviteItem>,
): FirstInviteItem {
  return { missing: [], ...fields };
}

const PAYER_LABEL: Record<AiPayerChoice, string> = {
  company_account: 'Company account',
  pooled_seats: 'Pooled seats',
  bring_your_own: 'Everyone brings their own',
};

/** The checklist as the server computes it from the mock's state. */
export function mockChecklist(): FirstInviteChecklist {
  const st = mockState.firstInvite;
  const items: FirstInviteItem[] = [
    mockLocalMode()
      ? item({
          id: 'account',
          required: true,
          state: 'attention',
          detail: 'Create your account',
          missing: ['An account with your own address and password'],
        })
      : item({
          id: 'account',
          required: true,
          state: 'green',
          detail: 'You are signed in as Maya Lind (maya.lind@wrapt.example).',
        }),
    st.address
      ? item({
          id: 'address',
          required: true,
          state: 'green',
          detail: 'Wrapt answers at https://work.wrapt.example.',
        })
      : item({
          id: 'address',
          required: true,
          state: 'blocked',
          detail: 'Move Wrapt to a server first',
          missing: ['A public HTTPS address'],
          link: {
            to: '/settings/move',
            disabled: false,
            note: 'Wrapt answers only on this computer or your home network. Move it to a server with a public address; a free wrapt.sh name comes later.',
          },
        }),
    st.signin
      ? item({
          id: 'signin',
          required: true,
          state: 'green',
          detail: 'Google and password, sign-up by invitation only.',
          link: { to: '/admin/signin', disabled: false },
        })
      : item({
          id: 'signin',
          required: true,
          state: 'attention',
          detail:
            'No sign-in method works for other people yet. Turn on a password or an OIDC provider such as Google (sign-up by invitation only).',
          missing: ['A password or an OIDC provider'],
          link: { to: '/admin/signin', disabled: false },
        }),
    item({
      id: 'runners',
      // Shown, never blocking: threads wait for a runner.
      required: false,
      state: st.runners ? 'green' : 'attention',
      detail: st.runners
        ? 'Every shared runner is acknowledged.'
        : 'Two runners are set up. Check what changes when a second person becomes active.',
      missing: st.runners ? [] : ['shared-daemon-01'],
      runners: [
        {
          name: 'managed-local',
          kind: 'host',
          kind_label: 'Managed local runner',
          enabled: true,
          acknowledged: false,
          effect: 'stops taking threads once a second person is active',
        },
        {
          name: 'shared-daemon-01',
          kind: 'docker',
          kind_label: 'Shared daemon',
          enabled: true,
          acknowledged: st.runners,
          effect: st.runners
            ? 'acknowledged'
            : "needs your acknowledgement that every active person's threads run on it",
        },
      ],
      link: { to: '/admin/runners', disabled: false },
    }),
    st.payer
      ? item({
          id: 'ai',
          required: true,
          state: 'green',
          detail: `${PAYER_LABEL[st.payer.choice]}, chosen by ${st.payer.chosenBy}.`,
        })
      : item({
          id: 'ai',
          required: true,
          state: 'attention',
          detail: 'Choose who pays for the AI accounts threads run on.',
          missing: ['A choice of who pays'],
        }),
    mockState.onboarding.emailEnabled
      ? item({
          id: 'mail',
          required: false,
          state: 'green',
          detail: 'Mail is set up: invites go out by email.',
        })
      : item({
          id: 'mail',
          required: false,
          state: 'off',
          detail: 'Without mail you copy each invite link and send it yourself.',
          link: { to: '/admin/email', disabled: false },
        }),
  ];
  return {
    phase: firstInvitePending() ? 'pending' : 'done',
    ready: items.every((i) => !i.required || i.state === 'green'),
    items,
  };
}

function payerView(): AiPayerView {
  const st = mockState.firstInvite;
  return {
    choice: st.payer?.choice ?? null,
    chosen_by: st.payer?.chosenBy ?? null,
    chosen_at: st.payer?.chosenAt ?? null,
    // As the server answers: the acceptance joins through the current choice, so it is `null`
    // after pooled -> company even though the recorded acceptance is reused later.
    acceptance: st.payer?.choice === 'pooled_seats' ? st.acceptance : null,
    options: [
      {
        choice: 'company_account',
        selectable: st.companySeat,
        reason: st.companySeat ? null : WHO_COMPANY,
      },
      { choice: 'pooled_seats', selectable: true, reason: null },
      { choice: 'bring_your_own', selectable: false, reason: WHO_BYO },
    ],
  };
}

function adminOnly(auth: Authed | Response): Authed | Response {
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin'
    ? auth
    : problem(403, 'forbidden', 'Only administrators can do this');
}

function nameOf(session: MockSession): string {
  return findMockUser(session.userId)?.user.display_name ?? 'An administrator';
}

export const firstInviteHandlers: HttpHandler[] = [
  http.get('/api/v1/admin/first-invite', () => {
    const auth = adminOnly(authenticate());
    if (auth instanceof Response) return auth;
    return HttpResponse.json(mockChecklist(), { headers: noStore });
  }),

  http.get('/api/v1/admin/ai-payer', () => {
    const auth = adminOnly(authenticate());
    if (auth instanceof Response) return auth;
    return HttpResponse.json(payerView(), { headers: noStore });
  }),

  http.patch('/api/v1/admin/ai-payer', async ({ request }) => {
    const auth = adminOnly(authenticateUnsafe(request));
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const choice = body['choice'] as AiPayerChoice;
    if (!(choice in PAYER_LABEL))
      return problem(422, 'validation_failed', 'Invalid choice', {
        errors: [{ pointer: '/choice', code: 'enum' }],
      });
    const st = mockState.firstInvite;
    if (choice === 'bring_your_own')
      return problem(409, 'not_available_yet', WHO_BYO, { detail: WHO_BYO });
    if (choice === 'company_account' && !st.companySeat)
      return problem(409, 'no_organization_seat', WHO_COMPANY, { detail: WHO_COMPANY });
    if (choice === 'pooled_seats' && st.acceptance === null) {
      const acceptance = body['acceptance'];
      if (typeof acceptance !== 'object' || acceptance === null)
        return problem(422, 'validation_failed', ACCEPT_REFERENCE_MISSING, {
          errors: [{ pointer: '/acceptance', code: 'required' }],
        });
      if (mockState.stepUpRequired)
        return problem(403, 'step_up_required', 'Confirm it is you', {
          detail: 'Sign in again to record the acceptance.',
        });
      const fields = acceptance as Record<string, unknown>;
      st.acceptance = {
        id: '0192f3a0-0000-7000-8000-0000000000c2',
        accepted_by: auth.session.userId,
        accepted_at: new Date().toISOString(),
        note: typeof fields['note'] === 'string' ? fields['note'] : '',
        reference: typeof fields['reference'] === 'string' ? fields['reference'] : '',
      };
    }
    st.payer = { choice, chosenBy: nameOf(auth.session), chosenAt: new Date().toISOString() };
    return HttpResponse.json(payerView(), { headers: noStore });
  }),
];
