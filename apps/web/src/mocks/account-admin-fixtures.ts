import type { Paths } from '@wrapt/api-client/client';

/**
 * Fictional data of the account and sign-in admin mocks (ADR-0120, OS6g-2): the signed-in
 * person's password and linked sign-in methods, and the requests to join.
 */

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;

type SignInMethods = Json<Paths['/api/v1/me/sign-in-methods']['get']['responses'][200]>;
type LinkedIdentity = SignInMethods['identities'][number];
type LinkableProvider = SignInMethods['linkable'][number];
type SignupRequestPage = Json<Paths['/api/v1/admin/signup-requests']['get']['responses'][200]>;
type SignupRequestView = SignupRequestPage['items'][number];

export type { LinkableProvider, LinkedIdentity, SignupRequestView };

/** The current password of the mock person; any other answer is `incorrect`. Fictional. */
export const MOCK_PASSWORD = 'correct-horse-battery';

/** A linked identity with the slug of its provider (the server keeps it; the list drops it). */
export interface MockIdentity extends LinkedIdentity {
  slug: string;
}

export interface MockAccountState {
  /** Password sign-in is on for the instance (`[identity.password] enabled`). */
  passwordEnabled: boolean;
  passwordSet: boolean;
  passwordChangedAt: string | null;
  identities: MockIdentity[];
  signupRequests: SignupRequestView[];
}

/** Every provider a person could link, in sign-in page order. */
export const MOCK_LINKABLE: readonly LinkableProvider[] = [
  { slug: 'google', display_name: 'Google', preset: 'google' },
  { slug: 'acme-sso', display_name: 'Acme SSO', preset: null },
];

const ADMIN_ID = '0192f3a0-0000-7000-8000-000000000001';

const request = (
  n: number,
  email: string | null,
  status: SignupRequestView['status'],
  requestedAt: string,
  over: Partial<SignupRequestView> = {},
): SignupRequestView => ({
  id: `0195f000-0000-7000-8002-${String(n).padStart(12, '0')}`,
  email,
  status,
  role: null,
  source: 'mail',
  requested_at: requestedAt,
  confirmed_at: requestedAt,
  decided_at: null,
  decided_by: null,
  user_id: null,
  ...over,
});

export function initialSignupRequests(): SignupRequestView[] {
  return [
    request(1, 'jonas.weber@wrapt.example', 'pending', '2026-10-20T11:12:00Z'),
    request(2, 'amira.khan@wrapt.example', 'pending', '2026-10-20T09:40:00Z'),
    request(3, 'carlos.vega@wrapt.example', 'pending', '2026-10-19T16:05:00Z', {
      source: 'oidc',
    }),
    request(4, null, 'approved', '2026-10-19T09:30:00Z', {
      role: 'member',
      decided_at: '2026-10-19T10:30:00Z',
      decided_by: ADMIN_ID,
      user_id: '0195f000-0000-7000-8003-000000000004',
    }),
    request(5, 'zoe.lang@wrapt.example', 'denied', '2026-10-18T14:00:00Z', {
      decided_at: '2026-10-18T15:02:00Z',
      decided_by: ADMIN_ID,
    }),
  ];
}

export function initialAccount(): MockAccountState {
  return {
    passwordEnabled: true,
    passwordSet: true,
    passwordChangedAt: '2026-10-01T09:00:00Z',
    identities: [
      {
        id: 'google',
        slug: 'google',
        provider_name: 'Google',
        preset: 'google',
        linked_at: '2026-09-02T10:00:00Z',
        last_login_at: '2026-10-20T08:15:00Z',
      },
    ],
    signupRequests: initialSignupRequests(),
  };
}
