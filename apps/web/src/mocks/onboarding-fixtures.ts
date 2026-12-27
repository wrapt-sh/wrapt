import type {
  InvitePreview,
  InviteRetry,
  InviteView,
  OnboardingPersonRef,
  OnboardingState,
} from '@wrapt/api-client/platform';
import { MOCK_PENDING_USER_ID, MOCK_USERS } from './fixtures';

/**
 * Fictional onboarding data of the mock API (ADR-0109). The person ids are the `MOCK_USERS`
 * ids; invite addresses live at `wrapt.example` (the workspace domain) or `partner.example`.
 */

export const MOCK_WORKSPACE_DOMAIN = 'wrapt.example';
/** The link origin of the mock server. */
export const MOCK_INVITE_ORIGIN = 'https://wrapt.example';
/** Invites live 24 hours (ADR-0109 section 2). */
export const INVITE_TTL_MS = 24 * 3_600_000;

/** The instance policy of one onboarding step (OS6e): `off` hides it from everyone. */
export type MockStepPolicy = 'required' | 'optional' | 'off';

/** What the mock keeps about one person's onboarding. */
export interface MockOnboardingPerson {
  state: OnboardingState;
  onboardedAt: string | null;
  needsAttention: boolean;
  invitedBy: OnboardingPersonRef | null;
  /** The person ticked "I shared my Granola notes". */
  granola: boolean;
}

/** An invite with its token, which the real server keeps only as a hash. */
export interface MockInvite extends InviteView {
  token: string;
}

export interface MockOnboardingState {
  /** By user id; a person without an entry is `done`. */
  people: Record<string, MockOnboardingPerson>;
  invites: MockInvite[];
  /** Counts minted ids and tokens. */
  seq: number;
  /** The invite the retry cookie would hold; tests and mocks set it. */
  retry: InviteRetry | null;
  /** Whether the mock server can send email. */
  emailEnabled: boolean;
  /** Whether the checklist lists the optional `email` step (OB4, ADR-0110); off until the screens ship. */
  emailStep: boolean;
  /** The instance policy by step id (OS6e); a company-like start: Google and Acme required. */
  policies: Record<string, MockStepPolicy>;
}

export const MOCK_TOKENS = {
  member: 'hrn_inv_mock_member',
  guest: 'hrn_inv_mock_guest',
  expired: 'hrn_inv_mock_expired',
  used: 'hrn_inv_mock_used',
  revoked: 'hrn_inv_mock_revoked',
} as const;

const idOf = (handle: string) => {
  const found = MOCK_USERS.find((u) => u.user.handle === handle);
  if (!found) throw new Error(`No mock user ${handle}`);
  return found.user.id;
};
const personRef = (handle: string): OnboardingPersonRef => {
  const found = MOCK_USERS.find((u) => u.user.handle === handle);
  if (!found) throw new Error(`No mock user ${handle}`);
  return { id: found.user.id, name: found.user.display_name };
};

const person = (
  state: OnboardingState,
  more: Partial<MockOnboardingPerson> = {},
): MockOnboardingPerson => ({
  state,
  onboardedAt: state === 'done' ? '2026-10-01T09:00:00Z' : null,
  needsAttention: false,
  invitedBy: null,
  granola: false,
  ...more,
});

/** The states of the mockup's people: done, needs attention, pending, guest. */
export function initialOnboardingPeople(): Record<string, MockOnboardingPerson> {
  const maya = personRef('@maya');
  return {
    [idOf('@maya')]: person('done'),
    [idOf('@tom')]: person('done', { invitedBy: maya }),
    [idOf('@gwen')]: person('not_required', { invitedBy: maya }),
    // A completed person whose required Google connection needs reconnect (SHL-FR-121).
    [idOf('@ines')]: person('done', { needsAttention: true, invitedBy: maya }),
    [idOf('@omar')]: person('done', { invitedBy: maya }),
    [idOf('@lena')]: person('done'),
    [idOf('@tom_')]: person('done', { invitedBy: maya }),
    [MOCK_PENDING_USER_ID]: person('pending', { invitedBy: maya }),
  };
}

const hoursFromNow = (h: number) => new Date(Date.now() + h * 3_600_000).toISOString();
const hoursAgo = (h: number) => hoursFromNow(-h);

/** Lena Brandt (pending, 19 hours left) and Omar Said (expired): the mockup's invited rows. */
export function initialInvites(): MockInvite[] {
  const maya = personRef('@maya');
  return [
    {
      id: '0192f3a0-0000-7000-8000-00000000e001',
      token: MOCK_TOKENS.member,
      email: 'lena.brandt@wrapt.example',
      role: 'member',
      state: 'pending',
      revoke_reason: null,
      created_at: hoursAgo(5),
      expires_at: hoursFromNow(19),
      redeemed_at: null,
      revoked_at: null,
      invited_by: maya,
      redeemed_user: null,
      delivery: 'email',
    },
    {
      id: '0192f3a0-0000-7000-8000-00000000e002',
      token: MOCK_TOKENS.expired,
      email: 'omar.said@wrapt.example',
      role: 'member',
      state: 'expired',
      revoke_reason: null,
      created_at: hoursAgo(30),
      expires_at: hoursAgo(6),
      redeemed_at: null,
      revoked_at: null,
      invited_by: maya,
      redeemed_user: null,
      delivery: 'link',
    },
  ];
}

/**
 * Tokens that preview without being listed: a guest invite, one already used and one revoked.
 * Any other unknown token answers `404`.
 */
export function previewFixtures(): Record<string, InvitePreview> {
  return {
    [MOCK_TOKENS.guest]: {
      state: 'pending',
      email: 'ines.duarte@partner.example',
      role: 'guest',
      invited_by_name: 'Maya Lind',
      expires_at: hoursFromNow(12),
    },
    [MOCK_TOKENS.used]: {
      state: 'redeemed',
      email: 'daniel.park@wrapt.example',
      role: 'member',
      invited_by_name: 'Maya Lind',
      expires_at: hoursAgo(20),
    },
    [MOCK_TOKENS.revoked]: {
      state: 'revoked',
      email: 'sofia.reyes@wrapt.example',
      role: 'member',
      invited_by_name: 'Maya Lind',
      expires_at: hoursFromNow(3),
    },
  };
}

export function initialOnboarding(): MockOnboardingState {
  return {
    people: initialOnboardingPeople(),
    invites: initialInvites(),
    seq: 0,
    retry: null,
    emailEnabled: true,
    emailStep: true,
    policies: {
      google: 'required',
      acme: 'required',
      granola: 'optional',
      github: 'optional',
      email: 'optional',
    },
  };
}
