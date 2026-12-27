import type { EnvironmentView, ProviderView, SignupPolicy } from '@/shell/setup/panel-api';
import type { MailTestCode } from '@/shell/mail-delivery/api';
import type { SetupStep } from '@/shell/setup/api';
import type { LocalRunnerState } from '@/shell/setup/local-runner-types';

/**
 * Fictional data of the instance setup mock (ADR-0120, OS6g). The steps are the registry in its
 * final order; only `admin` is done when setup opens.
 */

const WHEN = '2026-11-20T09:00:00Z';

/** The instance's outgoing mail as the mock holds it (OS6j). The password is only a flag. */
export interface MockMailDelivery {
  /** `config` is the server configuration: read-only, every save is `409 mail_set_in_config`. */
  source: 'off' | 'config' | 'settings';
  /** Whether the server has an encryption key for the vault. */
  vault: boolean;
  version: number;
  transport: 'off' | 'smtp' | 'ses';
  from_address: string;
  from_name: string;
  smtp: { host: string; port: number; tls: string; username: string | null; passwordSet: boolean };
  ses: { region: string; role_arn: string | null };
  /** The code the next test message answers with; `null` is a sent message. */
  testCode: MailTestCode | null;
}

/** The managed local runner (OV2) as the mock holds it; `polls` counts the reads since `enable`. */
export interface MockLocalRunner {
  enabled: boolean;
  state: LocalRunnerState;
  last_error: string | null;
  polls: number;
  /** When set, the next `enable` ends in `failed` with this reason. */
  failWith: string | null;
}

export interface MockSetupState {
  steps: SetupStep[];
  /** `pending` until `POST /admin/instance/setup:complete`. */
  setupState: 'pending' | 'complete';
  /** When setup finished, and the display name of who finished it (null: not recorded). */
  completedAt: string | null;
  completedBy: string | null;
  preset: string | null;
  /** Whether a setup link or code was exchanged (`GET /auth/setup/session` answers 204). */
  setupSessionLive: boolean;
  /** Whether `presets/{id}:apply` was posted (`InstanceView.preset_applied`). */
  presetApplied: boolean;
  /**
   * Whether `POST /me/account:create` ran (OV1b): the `local-owner` scenario is in local mode
   * until then (`mockLocalMode` in `auth.ts`).
   */
  accountCreated: boolean;
  /** What `GET /admin/instance/environment` answers; see `MockEnvironmentScenario`. */
  environment: MockEnvironmentScenario;
  /** Whether OV2's `/admin/local-runner` exists on this mock (absent: 404, feature detection). */
  localRunnerApi: 'present' | 'absent';
  localRunner: MockLocalRunner;
  /** `none`: the first read empties the seat pool once, so no AI account exists. */
  aiScenario: 'seeded' | 'none';
  aiScenarioApplied: boolean;
  providers: ProviderView[];
  signup: SignupPolicy;
  /** Records tagged as sample data, by module. */
  demo: Record<string, number>;
  /** Outgoing mail (`/admin/mail`). */
  mail: MockMailDelivery;
}

const step = (
  id: string,
  order: number,
  title: string,
  description: string,
  over: Partial<SetupStep> = {},
): SetupStep => ({ id, order, title, description, required: false, state: 'todo', ...over });

export function initialSetupSteps(): SetupStep[] {
  return [
    step('admin', 1, 'Administrator', 'The first administrator exists.', {
      required: true,
      state: 'done',
    }),
    step('instance', 2, 'Instance', 'Name this instance and check its address.', {
      required: true,
    }),
    step('sign_in', 3, 'Sign-in methods', 'Choose how people sign in.', { required: true }),
    step('plugins', 4, 'Plugins', 'Choose the plugins this instance runs.'),
    step('runner', 5, 'Thread runner', 'Where agent threads run.', {
      detail: 'No runner profile is enabled.',
    }),
    // Between the runner and the Mail step (the server orders them runner, ai, mail).
    step('ai', 5.5, 'AI accounts', 'Connect Claude Code or Codex.'),
  ];
}

const provider = (
  slug: string,
  displayName: string,
  order: number,
  over: Partial<ProviderView> = {},
): ProviderView => ({
  id: `0195f000-0000-7000-8000-${slug.padEnd(12, '0').slice(0, 12)}`,
  slug,
  kind: slug === 'password' ? 'password' : 'oidc',
  display_name: displayName,
  display_order: order,
  enabled: false,
  has_secret: slug !== 'password',
  credential_source: slug === 'password' ? 'database' : 'config',
  client_id: slug === 'password' ? null : 'client-id.example',
  issuer_url: slug === 'acme-sso' ? 'https://sso.acme.example' : null,
  preset: slug === 'google' ? 'google' : null,
  revision: 1,
  scopes: [],
  trusted_for_email: slug === 'google',
  created_at: WHEN,
  updated_at: WHEN,
  ...over,
});

/** The visual specs choose the mail scenario with `localStorage['wrapt.mock.mail']`. */
export const MOCK_MAIL_KEY = 'wrapt.mock.mail';

/**
 * - `smtp`: SMTP saved from the settings, with a saved password.
 * - `config`: set in the server configuration (read-only).
 * - `no-vault`: no encryption key on the server.
 * - `fails`: SMTP saved, and the test message fails (sign-in refused).
 * Any of them also adds the Mail step to the checklist. Unset: mail is off and there is no Mail step.
 */
export type MockMailScenario = 'smtp' | 'config' | 'no-vault' | 'fails';

export function mockMailScenario(): MockMailScenario | null {
  try {
    const value = globalThis.localStorage.getItem(MOCK_MAIL_KEY);
    return value === 'smtp' || value === 'config' || value === 'no-vault' || value === 'fails'
      ? value
      : null;
  } catch {
    return null;
  }
}

function initialMail(scenario: MockMailScenario | null): MockMailDelivery {
  const off: MockMailDelivery = {
    source: 'off',
    vault: true,
    version: 1,
    transport: 'off',
    from_address: '',
    from_name: '',
    smtp: { host: '', port: 587, tls: 'starttls', username: null, passwordSet: false },
    ses: { region: '', role_arn: null },
    testCode: null,
  };
  if (scenario === null) return off;
  const smtp: MockMailDelivery = {
    ...off,
    source: 'settings',
    version: 2,
    transport: 'smtp',
    from_address: 'wrapt@wrapt.example',
    from_name: 'Wrapt',
    smtp: {
      host: 'smtp.wrapt.example',
      port: 587,
      tls: 'starttls',
      username: 'mailer@wrapt.example',
      passwordSet: true,
    },
  };
  if (scenario === 'config') return { ...smtp, source: 'config' };
  if (scenario === 'no-vault') return { ...off, vault: false };
  if (scenario === 'fails') return { ...smtp, testCode: 'auth_failed' };
  return smtp;
}

export function initialSetup(): MockSetupState {
  const scenario = mockMailScenario();
  return {
    steps:
      scenario === null
        ? initialSetupSteps()
        : [
            ...initialSetupSteps(),
            step('mail', 6, 'Mail', 'Send invites and reset links by email.'),
          ],
    setupState: 'pending',
    completedAt: null,
    completedBy: null,
    preset: mockPreset(),
    setupSessionLive: false,
    presetApplied: false,
    accountCreated: false,
    environment: mockEnvironmentScenario(),
    localRunnerApi: mockLocalRunnerApi(),
    localRunner: { enabled: false, state: 'off', last_error: null, polls: 0, failWith: null },
    aiScenario: mockAiScenario(),
    aiScenarioApplied: false,
    providers: [
      provider('password', 'Password', 1, { enabled: true }),
      provider('google', 'Google', 2, { enabled: true }),
      provider('acme-sso', 'Acme SSO', 3),
    ],
    signup: {
      mode: 'invite',
      domains: [],
      domain_role: 'member',
      revision: 1,
      updated_at: null,
      verification_available: true,
    },
    demo: {},
    mail: initialMail(scenario),
  };
}

/** The visual specs choose the environment with `localStorage['wrapt.mock.environment']`. */
export const MOCK_ENVIRONMENT_KEY = 'wrapt.mock.environment';
/** `absent` makes OV2's `/admin/local-runner` answer 404: `localStorage['wrapt.mock.local-runner']`. */
export const MOCK_LOCAL_RUNNER_KEY = 'wrapt.mock.local-runner';
/** `none`: no AI account yet: `localStorage['wrapt.mock.ai']`. */
export const MOCK_AI_KEY = 'wrapt.mock.ai';
/**
 * `local`, `personal` or `company`: the usage the mock instance was set up with, not yet applied
 * (setup applies it): `localStorage['wrapt.mock.preset']`. Unset: no preset.
 */
export const MOCK_PRESET_KEY = 'wrapt.mock.preset';

/**
 * - `local-ready`: a Mac, opened on localhost, with git, tmux, node and Claude Code.
 * - `local-missing-claude`: the same without Claude Code and Codex.
 * - `server`: a Linux server opened on its public address, with three members.
 * - `container`: a Linux server in a container, as root, with no Docker.
 * Unset: `local-ready`.
 */
export type MockEnvironmentScenario =
  'local-ready' | 'local-missing-claude' | 'server' | 'container';

const ENVIRONMENTS: readonly MockEnvironmentScenario[] = [
  'local-ready',
  'local-missing-claude',
  'server',
  'container',
];

function stored(key: string): string | null {
  try {
    return globalThis.localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function mockEnvironmentScenario(): MockEnvironmentScenario {
  const value = stored(MOCK_ENVIRONMENT_KEY);
  return ENVIRONMENTS.find((e) => e === value) ?? 'local-ready';
}

export function mockLocalRunnerApi(): 'present' | 'absent' {
  return stored(MOCK_LOCAL_RUNNER_KEY) === 'absent' ? 'absent' : 'present';
}

export function mockPreset(): string | null {
  const value = stored(MOCK_PRESET_KEY);
  return value === 'local' || value === 'personal' || value === 'company' ? value : null;
}

export function mockAiScenario(): 'seeded' | 'none' {
  return stored(MOCK_AI_KEY) === 'none' ? 'none' : 'seeded';
}

const found = (version: string) => ({ found: true, version });
const missing = { found: false };

/**
 * The environment answer of a scenario (fictional). `members`, `runners` and `local_runner` come
 * from the caller: they follow the rest of the mock state.
 */
export function environmentView(
  scenario: MockEnvironmentScenario,
  rest: Pick<EnvironmentView, 'members' | 'runners' | 'local_runner'>,
): EnvironmentView {
  const base: EnvironmentView = {
    os: 'macos',
    arch: 'aarch64',
    in_container: false,
    as_root: false,
    origin_loopback: true,
    public_origin_loopback: true,
    tools: {
      git: found('git version 2.47.1'),
      tmux: found('tmux 3.5a'),
      node: found('v22.11.0'),
      claude: found('2.1.0 (Claude Code)'),
      codex: missing,
      opencode: missing,
      limactl: missing,
      docker: found('Docker version 27.3.1'),
    },
    docker_daemon: { reachable: true, threads_vm: false },
    seat_store: true,
    vault: true,
    sandbox_listener: 'none',
    host_runner_file_enabled: false,
    console: 'available',
    ...rest,
  };
  switch (scenario) {
    case 'local-ready':
      return base;
    case 'local-missing-claude':
      return { ...base, tools: { ...base.tools, claude: missing, codex: missing } };
    case 'server':
      return {
        ...base,
        os: 'linux',
        arch: 'x86_64',
        origin_loopback: false,
        public_origin_loopback: false,
        tools: { ...base.tools, claude: missing },
        docker_daemon: { reachable: true, threads_vm: true },
        sandbox_listener: 'loopback',
      };
    case 'container':
      return {
        ...base,
        os: 'linux',
        arch: 'x86_64',
        in_container: true,
        as_root: true,
        origin_loopback: false,
        public_origin_loopback: false,
        tools: {
          ...base.tools,
          claude: missing,
          tmux: missing,
          docker: missing,
        },
        docker_daemon: { reachable: false, threads_vm: false },
        console: 'unavailable',
      };
  }
}

/** The three presets of `GET /admin/instance/presets`, in the order the page offers them. */
export const MOCK_PRESETS = [
  {
    id: 'local',
    title: 'Just me, on this computer',
    description: 'One person, Tasks and Notes, agents on this computer, sign-up closed.',
    emphasis: ['runner', 'ai'],
    host_worktree: true,
    plugins: ['tasks', 'notes'],
    runner_note: 'Worktrees on this computer are the quickest start.',
    sign_up: 'closed',
  },
  {
    id: 'personal',
    title: 'Just me, on a server',
    description: 'One person, a few plugins, sign-up closed.',
    emphasis: ['runner'],
    host_worktree: true,
    plugins: ['tasks', 'notes', 'threads'],
    runner_note: 'The host-worktree runner is the quickest start.',
    sign_up: 'closed',
  },
  {
    id: 'company',
    title: 'My team',
    description: 'A team: more plugins, invite-only sign-up.',
    emphasis: ['sign_in', 'plugins'],
    host_worktree: false,
    plugins: ['tasks', 'notes', 'threads', 'meetings', 'crm'],
    runner_note: 'Use a container runner for shared use.',
    sign_up: 'invite',
  },
] as const;
