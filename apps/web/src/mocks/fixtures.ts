import type {
  AdminGrant,
  AdminUser,
  Bootstrap,
  DataClass,
  PatSummary,
  Role,
  SessionSummary,
  UserView,
} from '@wrapt/api-client/platform';

/**
 * Fictional data for the MSW mock API and the mock sign-in page (plan 4.7). Everything lives at
 * `wrapt.example`. None of this ships: `check-budgets.ts` fails a build that contains it (D16).
 */

export const MOCK_RELEASE = '2026.10.23+mock';
export const MOCK_MIN_CLIENT_VERSION = '2026.10.01';
export const MOCK_ENVIRONMENT: Bootstrap['environment'] = {
  name: 'development',
  data_mode: 'sample',
};
export const MOCK_MODULES: string[] = __WRAPT_CORE__
  ? ['threads', 'loops']
  : [
      'tasks',
      'notes',
      'boards',
      'threads',
      'loops',
      'meetings',
      'web',
      'product',
      'revenue',
      'ab',
      'crm',
      'campaigns',
    ];
/** Feature flags that are on in mock mode (a module's `gate.feature`). */
export const MOCK_FEATURES: string[] = __WRAPT_CORE__
  ? ['threads.enabled', 'loops.enabled']
  : [
      'notes.enabled',
      'boards.enabled',
      'threads.enabled',
      'loops.enabled',
      'meetings.enabled',
      'crm.enabled',
      'web.enabled',
      'product.enabled',
      'ab.enabled',
      'campaigns.enabled',
    ];

export interface MockUser {
  user: UserView;
  role: Role;
  dataClasses: DataClass[];
  status: AdminUser['status'];
}

export const MOCK_USERS: readonly MockUser[] = [
  {
    user: {
      id: '0192f3a0-0000-7000-8000-000000000001',
      email: 'maya@wrapt.example',
      handle: '@maya',
      display_name: 'Maya Lind',
      avatar_url: null,
      timezone: 'Europe/Berlin',
    },
    role: 'admin',
    dataClasses: ['crm.pii', 'revenue', 'analytics.pii'],
    status: 'active',
  },
  {
    user: {
      id: '0192f3a0-0000-7000-8000-000000000002',
      email: 'tom@wrapt.example',
      handle: '@tom',
      display_name: 'Tom Becker',
      avatar_url: null,
      timezone: 'America/New_York',
    },
    role: 'member',
    dataClasses: [],
    status: 'active',
  },
  {
    user: {
      id: '0192f3a0-0000-7000-8000-000000000003',
      email: 'gwen@wrapt.example',
      handle: '@gwen',
      display_name: 'Gwen Hart',
      avatar_url: null,
      timezone: 'Europe/London',
    },
    role: 'guest',
    dataClasses: [],
    status: 'active',
  },
  {
    user: {
      id: '0192f3a0-0000-7000-8000-000000000004',
      email: 'ines@wrapt.example',
      handle: '@ines',
      display_name: 'Ines Moreau',
      avatar_url: null,
      timezone: 'Europe/Berlin',
    },
    role: 'member',
    dataClasses: [],
    status: 'active',
  },
  {
    user: {
      id: '0192f3a0-0000-7000-8000-000000000005',
      email: 'omar@wrapt.example',
      handle: '@omar',
      display_name: 'Omar Haddad',
      avatar_url: null,
      timezone: 'Europe/Berlin',
    },
    role: 'member',
    dataClasses: [],
    status: 'active',
  },
  {
    user: {
      id: '0192f3a0-0000-7000-8000-000000000006',
      email: 'lena@wrapt.example',
      handle: '@lena',
      display_name: 'Lena Vogel',
      avatar_url: null,
      timezone: 'Europe/Berlin',
    },
    role: 'member',
    dataClasses: [],
    status: 'deactivated',
  },
  {
    user: {
      id: '0192f3a0-0000-7000-8000-000000000007',
      email: 'tomasz@wrapt.example',
      handle: '@tom_',
      display_name: 'Tomasz Nowak',
      avatar_url: null,
      timezone: 'Europe/Warsaw',
    },
    role: 'member',
    dataClasses: [],
    status: 'active',
  },
  // Gated by onboarding (ADR-0109): signs in to the checklist. Last, so indexes stay stable.
  {
    user: {
      id: '0192f3a0-0000-7000-8000-000000000008',
      email: 'priya.rao@wrapt.example',
      handle: '@priya',
      display_name: 'Priya Rao',
      avatar_url: null,
      timezone: 'Asia/Kolkata',
    },
    role: 'member',
    dataClasses: [],
    status: 'active',
  },
];

/** The mock person who is gated by onboarding: sign in as her to see the checklist. */
export const MOCK_PENDING_USER_ID = '0192f3a0-0000-7000-8000-000000000008';

export function findMockUser(id: string): MockUser | undefined {
  return MOCK_USERS.find((u) => u.user.id === id);
}

const SEED_REASONS: Partial<Record<DataClass, string>> = {
  revenue: 'Monthly revenue review',
  'crm.pii': 'Works the sales pipeline',
  'analytics.pii': 'Runs the lead attribution reports',
};

/** The grants behind `MOCK_USERS[].dataClasses`, Maya as the granter: the seed of `mockState.grants`. */
export function initialGrants(): AdminGrant[] {
  const granter = MOCK_USERS[0]?.user;
  const grants: AdminGrant[] = [];
  for (const { user, dataClasses } of MOCK_USERS) {
    for (const data_class of dataClasses) {
      grants.push({
        id: `0192f3a0-0000-7000-8000-0000000d${String(grants.length + 1).padStart(4, '0')}`,
        user_id: user.id,
        data_class,
        reason: SEED_REASONS[data_class] ?? 'Granted for the pilot',
        granted_by: {
          id: granter?.id ?? user.id,
          name: granter?.display_name ?? user.display_name,
        },
        granted_at: '2026-10-05T09:00:00Z',
        expires_at: null,
        revoked_at: null,
      });
    }
  }
  return grants;
}

export function initialAdminUsers(): AdminUser[] {
  return MOCK_USERS.map(({ user, role, status }, index) => ({
    id: user.id,
    email: user.email,
    handle: user.handle,
    display_name: user.display_name,
    avatar_url: user.avatar_url,
    role,
    status,
    last_login_at:
      index === 2 || status !== 'active' ? null : `2026-10-${String(23 - index)}T08:15:00Z`,
    onboarding: {
      state: 'done',
      onboarded_at: '2026-10-01T08:00:00Z',
      steps_done: null,
      steps_total: null,
      needs_attention: false,
    },
    invited_by: null,
  }));
}

/** The sessions of a user; the one with `currentId` is marked `current`. */
export function initialSessions(currentId: string): SessionSummary[] {
  return [
    {
      id: currentId,
      created_at: '2026-10-23T08:00:00Z',
      last_seen_at: '2026-10-23T09:41:00Z',
      ip: '192.0.2.10',
      user_agent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Chrome/130.0',
      sign_in_method: 'dev',
      current: true,
    },
    {
      id: '0192f3a0-0000-7000-8000-0000000000a2',
      created_at: '2026-10-20T17:20:00Z',
      last_seen_at: '2026-10-22T18:02:00Z',
      ip: '198.51.100.7',
      user_agent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) Safari/605.1.15',
      sign_in_method: 'google',
      provider_name: 'Google',
      current: false,
    },
  ];
}

export function initialTokens(): PatSummary[] {
  return [
    {
      id: '0192f3a0-0000-7000-8000-0000000000b1',
      name: 'cli',
      scopes: ['tasks:write', 'notes:write'],
      created_at: '2026-10-01T10:00:00Z',
      expires_at: '2026-12-30T10:00:00Z',
      last_used_at: '2026-10-22T12:30:00Z',
    },
    {
      id: '0192f3a0-0000-7000-8000-0000000000b2',
      name: 'digest-agent',
      scopes: ['tasks:read', 'dc:crm.pii'],
      created_at: '2026-10-10T09:00:00Z',
      expires_at: '2027-01-08T09:00:00Z',
      last_used_at: null,
    },
  ];
}
