import type {
  AdminGrant,
  AdminUser,
  DataClass,
  PatSummary,
  Preferences,
  SessionSummary,
  Visit,
} from '@wrapt/api-client/platform';
import { initialSystemState } from './admin-fixtures';
import { initialAccount, type MockAccountState } from './account-admin-fixtures';
import { initialSetup, type MockSetupState } from './setup-fixtures';
import { initialFirstInvite, type MockFirstInviteState } from './first-invite-fixtures';
import { initialOnboarding, type MockOnboardingState } from './onboarding-fixtures';
import { mockSingleUser } from './auth-scenario';
import {
  MOCK_USERS,
  findMockUser,
  initialAdminUsers,
  initialGrants,
  initialSessions,
  initialTokens,
  type MockUser,
} from './fixtures';

/**
 * The preferences of a user who has saved none, as the shell module answers them (version 1);
 * `changes` override single members.
 */
export function defaultPreferences(changes: Partial<Preferences> = {}): Preferences {
  return {
    theme: 'system',
    single_key_shortcuts: true,
    time_zone: null,
    working_days: [1, 2, 3, 4, 5],
    digest_time: '08:30',
    quiet_hours: null,
    // eslint-disable-next-line @typescript-eslint/no-deprecated -- still required in the response until a later package removes it (home-launchpad HL1)
    recent_refs: [],
    notifications: {},
    version: 1,
    ...changes,
  };
}

/** Web Push (OS3f): the instance's public key, the person's title setting and this tab's registrations. */
export interface MockPushState {
  vapidPublicKey: string;
  title: 'generic' | 'item';
  /** Set by the first subscribe and kept when a device is removed (the server's `push_enabled`). */
  enabledOnce: boolean;
  subscriptions: { id: string; endpoint: string; vapidPublicKey: string }[];
  /** The next subscribe answers `409 push.key_changed` once (tests). */
  failNextWithKeyChanged: boolean;
}

/** A fictional 65-byte P-256 point, base64url (`0x04` then 64 filler bytes). */
export const MOCK_VAPID_KEY = (() => {
  const bytes = new Uint8Array(65);
  bytes[0] = 0x04;
  for (let i = 1; i < bytes.length; i += 1) bytes[i] = i - 1;
  let binary = '';
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
})();

export function initialPush(): MockPushState {
  return {
    vapidPublicKey: MOCK_VAPID_KEY,
    title: 'generic',
    enabledOnce: false,
    subscriptions: [],
    failNextWithKeyChanged: false,
  };
}

/** The mock server's memory. It survives a reload only for the sign-in (sessionStorage). */
const SESSION_KEY = 'wrapt.mock.session';

export interface MockSession {
  userId: string;
  sessionId: string;
  csrfToken: string;
}

function storage(): Storage | null {
  try {
    return globalThis.sessionStorage;
  } catch {
    return null;
  }
}

function random(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(12));
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

/** The mock session of this tab, or `undefined` when nobody is signed in. */
export function currentMockSession(): MockSession | undefined {
  try {
    const raw = storage()?.getItem(SESSION_KEY);
    if (!raw) return undefined;
    const value = JSON.parse(raw) as Partial<MockSession>;
    if (
      typeof value.userId === 'string' &&
      typeof value.sessionId === 'string' &&
      typeof value.csrfToken === 'string' &&
      findMockUser(value.userId)
    ) {
      return value as MockSession;
    }
  } catch {
    // A corrupt value is the same as no session.
  }
  return undefined;
}

export function currentMockUser(): MockUser | undefined {
  const session = currentMockSession();
  return session ? mockUserOf(session.userId) : undefined;
}

/** Starts a session for `userId`; every sign-in rotates the CSRF token (ADR-0009). */
export function startMockSession(userId: string): MockSession {
  const session: MockSession = {
    userId,
    sessionId: `0192f3a0-0000-7000-8000-${random().slice(0, 12)}`,
    csrfToken: `mock-csrf-${random()}`,
  };
  storage()?.setItem(SESSION_KEY, JSON.stringify(session));
  mockState.sessions = initialSessions(session.sessionId);
  mockState.authTime = Date.now();
  return session;
}

/** The name and time zone the local owner saved (`PATCH /me`); they outlive a reload like the session. */
const PROFILE_KEY = 'wrapt.mock.profile';

export interface MockProfileOverride {
  display_name?: string;
  timezone?: string;
}

export function mockProfileOverride(): MockProfileOverride {
  try {
    const raw = storage()?.getItem(PROFILE_KEY);
    if (raw) {
      const value = JSON.parse(raw) as MockProfileOverride;
      return {
        ...(typeof value.display_name === 'string' ? { display_name: value.display_name } : {}),
        ...(typeof value.timezone === 'string' ? { timezone: value.timezone } : {}),
      };
    }
  } catch {
    // A corrupt value is the same as none.
  }
  return {};
}

export function saveMockProfileOverride(changes: MockProfileOverride): void {
  try {
    storage()?.setItem(PROFILE_KEY, JSON.stringify({ ...mockProfileOverride(), ...changes }));
  } catch {
    // Nothing to keep.
  }
}

export function endMockSession(): void {
  try {
    storage()?.removeItem(SESSION_KEY);
  } catch {
    // Nothing to clear.
  }
}

/** The caller's passkeys and the method's state (OS6h); see `passkeys.ts`. */
export interface MockPasskeys {
  enabled: boolean;
  supported: boolean;
  /** Removing the last passkey is refused (it is the only way to sign in). */
  onlyMethod: boolean;
  items: { id: string; name: string; created_at: string; last_used_at: string | null }[];
}

/** Three fictional passkeys, as the mockup's Passkeys section shows them. */
export function initialPasskeys(): MockPasskeys {
  return {
    enabled: true,
    supported: true,
    onlyMethod: false,
    items: [
      {
        id: '0192f3a0-0000-7000-8000-0000000000b1',
        name: 'MacBook Touch ID',
        created_at: '2026-10-02T09:00:00Z',
        last_used_at: '2026-11-23T08:15:00Z',
      },
      {
        id: '0192f3a0-0000-7000-8000-0000000000b2',
        name: 'Work laptop key',
        created_at: '2026-10-19T09:00:00Z',
        last_used_at: '2026-11-20T08:15:00Z',
      },
      {
        id: '0192f3a0-0000-7000-8000-0000000000b3',
        name: 'Phone passkey',
        created_at: '2026-11-08T09:00:00Z',
        last_used_at: null,
      },
    ],
  };
}

export interface MockState {
  system: ReturnType<typeof initialSystemState>;
  /** Make token create/revoke and role changes answer `403 step_up_required`. */
  stepUpRequired: boolean;
  authTime: number;
  sessions: SessionSummary[];
  tokens: PatSummary[];
  users: AdminUser[];
  /** The one mutable source of every person's data classes (admin-grants D5); see `admin-grants.ts`. */
  grants: AdminGrant[];
  preferences: Preferences;
  /** Invites and each person's onboarding (ADR-0109); see `onboarding.ts`. */
  onboarding: MockOnboardingState;
  /** The first-invite checklist and who pays for AI (OV5d); see `first-invite.ts`. */
  firstInvite: MockFirstInviteState;
  /** The `feed_seq` the mock realtime server answers `welcome` with. */
  feedSeq: number;
  /** Web Push registrations and settings (OS3f); see `push.ts`. */
  push: MockPushState;
  /** The setup data of the instance (ADR-0120); see `setup.ts`. */
  setup: MockSetupState;
  /** The signed-in person's password and linked sign-in methods, the requests to join (OS6g-2); see `account-admin.ts`. */
  account: MockAccountState;
  /** The caller's passkeys (OS6h); see `passkeys.ts`. */
  passkeys: MockPasskeys;
  /** Each person's recent items, newest first (home-launchpad HL1); see `visits.ts`. */
  visits: Map<string, Visit[]>;
}

export const mockState: MockState = {
  system: initialSystemState(),
  stepUpRequired: false,
  authTime: Date.now(),
  sessions: [],
  tokens: initialTokens(),
  users: initialAdminUsers(),
  grants: initialGrants(),
  preferences: defaultPreferences(),
  onboarding: initialOnboarding(),
  firstInvite: initialFirstInvite(),
  feedSeq: 184_200,
  push: initialPush(),
  setup: initialSetup(),
  account: initialAccount(),
  passkeys: initialPasskeys(),
  visits: new Map(),
};

/** Back to the initial data (tests). Does not touch the sign-in. */
export function resetMockState(): void {
  mockState.system = initialSystemState();
  mockState.stepUpRequired = false;
  mockState.authTime = Date.now();
  mockState.sessions = [];
  mockState.tokens = initialTokens();
  mockState.users = initialAdminUsers();
  mockState.grants = initialGrants();
  mockState.preferences = defaultPreferences();
  mockState.onboarding = initialOnboarding();
  mockState.firstInvite = initialFirstInvite();
  mockState.feedSeq = 184_200;
  mockState.push = initialPush();
  mockState.setup = initialSetup();
  mockState.account = initialAccount();
  mockState.passkeys = initialPasskeys();
  mockState.visits = new Map();
  try {
    storage()?.removeItem(PROFILE_KEY);
  } catch {
    // Nothing to clear.
  }
  const session = currentMockSession();
  if (session) mockState.sessions = initialSessions(session.sessionId);
}

/** The built-in data classes, in the server's order (`DataClass::ALL`). */
const ALL_CLASSES: readonly DataClass[] = [
  'revenue',
  'crm.pii',
  'recordings.private',
  'analytics.pii',
  'secrets',
];

/** The system user that writes the single-user grants on the server (`SYSTEM_USER_ID`). */
const SYSTEM_GRANTER = { id: '00000000-0000-7000-8000-000000000001', name: 'Wrapt' };

/**
 * Single-user mode (admin-menu-groups plan D5, D7): the owner (`MOCK_USERS[0]`, whom the local
 * scenarios sign in) holds every class through a grant with no expiry. A class held only through an
 * expiring grant gets that grant revoked and a permanent `single_user` grant, as on the server.
 * Idempotent; nothing happens outside single-user mode. Every read of grants runs it first.
 */
export function ensureMockSingleUserGrants(): void {
  if (!mockSingleUser()) return;
  const owner = MOCK_USERS[0]?.user.id;
  if (owner === undefined) return;
  const now = new Date().toISOString();
  for (const data_class of ALL_CLASSES) {
    const live = mockState.grants.filter(
      (g) =>
        g.user_id === owner &&
        g.data_class === data_class &&
        g.revoked_at === null &&
        (g.expires_at === null || Date.parse(g.expires_at) > Date.parse(now)),
    );
    if (live.some((g) => g.expires_at === null)) continue;
    for (const g of live) g.revoked_at = now;
    mockState.grants.push({
      id: `0192f3a0-0000-7000-8000-0000000e${String(mockState.grants.length + 1).padStart(4, '0')}`,
      user_id: owner,
      data_class,
      reason: 'single_user',
      granted_by: SYSTEM_GRANTER,
      granted_at: now,
      expires_at: null,
      revoked_at: null,
    });
  }
}

/** The data classes a person holds now: their grants that are not revoked or expired. */
export function mockDataClasses(userId: string): DataClass[] {
  ensureMockSingleUserGrants();
  const now = Date.now();
  return mockState.grants
    .filter(
      (g) =>
        g.user_id === userId &&
        g.revoked_at === null &&
        (g.expires_at === null || Date.parse(g.expires_at) > now),
    )
    .map((g) => g.data_class);
}

/** A fixture person with the data classes of the grants, not the constant list. */
export function mockUserOf(userId: string): MockUser | undefined {
  const found = findMockUser(userId);
  return found && { ...found, dataClasses: mockDataClasses(userId) };
}
