import type { Bootstrap } from '@wrapt/api-client/platform';
import type { CurrentUser } from '../user';

/** The mock signed-in user: fictional, an admin holding the CRM data class. */
export const mockUser: CurrentUser = {
  id: 'u-maya',
  name: 'Maya Lind',
  handle: '@maya',
  role: 'admin',
  dataClasses: ['dc:crm.pii'],
};

/** The bootstrap the default services (tests, stories) carry; the app gets the real one at boot. */
export const mockBootstrap: Bootstrap = {
  user: {
    id: 'u-maya',
    email: 'maya@wrapt.example',
    handle: '@maya',
    display_name: 'Maya Lind',
    avatar_url: null,
    timezone: 'Europe/Berlin',
  },
  role: 'admin',
  data_classes: ['crm.pii'],
  csrf_token: 'mock-csrf-token',
  settings: {},
  // Client-visible gates that are on, as the server sends them (`tasks.enabled`, `notes.enabled` and `threads.enabled` are on by default).
  features: [
    'tasks.enabled',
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
  ],
  release: { version: 'dev', min_client_version: 'dev' },
  environment: { name: 'production', data_mode: 'real' },
  telemetry: { dsn: null },
  preferences: {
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
  },
  modules: ['tasks', 'threads'],
  onboarding: { state: 'done' },
  // Projects (PJ1a, ADR-0112): isolation is off, so the caller sees the one "Default" project.
  isolation: false,
  projects: [
    {
      id: '019a0000-0000-7000-8000-000000000001',
      slug: 'default',
      name: 'Default',
      role: 'admin',
      modules: [],
    },
  ],
};
