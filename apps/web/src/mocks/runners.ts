import type {
  AllowedFor,
  ProjectRunnerDefault,
  RunnerCapabilities,
  RunnerDefault,
  RunnerChoices,
  RunnerDiscovery,
  RunnerJoin,
  RunnerJoinState,
  RunnerList,
  RunnerOption,
  RunnerPairing,
  RunnerPairingInstaller,
  RunnerPairingList,
  RunnerPairingSummary,
  RunnerPairingToken,
  RunnerProfile,
  RunnerRef,
  RunnerState,
} from '@wrapt/api-client/platform';
import type { ProblemDocument } from '@wrapt/api-client/query';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { MOCK_USERS } from './fixtures';
import {
  authenticate,
  authenticateUnsafe,
  etag,
  expectedVersion,
  idempotencyStore,
  object,
  problem,
  roleOf,
  versionConflict,
  type Authed,
} from './http';
import { mockProjectSlug } from './projects';
import { mockState } from './state';
import {
  CLOUD_PROFILE_SEEDS,
  type CloudProfileSeed,
  initialServers,
  serverRefOf,
  type StoredServer,
} from './runner-servers-fixtures';

/*
 * The Admin > Runners API (OS4b, ADR-0117 section 5): `GET/POST /admin/runners`,
 * `GET/PATCH /admin/runners/{name}`, `:enable`, `:disable`, `:drain`, `:unpair`, `:setDefault` and
 * `:setProjectDefault`, and the member-facing `GET /threads/runners` (OV4e).
 * Administrators only. The fixtures are the four runners of the mockup (`mockup/runners.js`):
 * `default` (announced, shared, acknowledged, the instance default), `k8s-prod` with two project
 * overrides, the disabled `lab-docker` and `k8s-staging` with one. Three more show the pairing
 * states of OV4b: `attic-server` (a new machine waiting for its fingerprint to be confirmed),
 * `build-docker` (a new machine replacing its controller) and `studio-mini` (confirmed, its link
 * connected). OV4c adds two confirmed machines whose link has a problem: `edge-arm` (a runner too
 * old for Wrapt, never connected) and `garage-nuc` (offline, Wrapt cannot reach it). The
 * pairing routes (`:discover`, create, list, `:confirm`, `:cancel`, tokens, installer) live below. Test
 * toggles live on `mockRunners`; `resetMockRunners()` restores the data.
 */

interface RunnerWrite {
  method: string;
  path: string;
  idempotencyKey: string | null;
  ifMatch: string | null;
  body: unknown;
}

export interface StoredRunner {
  name: string;
  kind: string;
  enabled: boolean;
  implicit: boolean;
  allowed_for: AllowedFor;
  cross_thread: 'shared' | 'isolated';
  acknowledged_at: string | null;
  acknowledged_by: string | null;
  capabilities: RunnerCapabilities;
  config: Record<string, string | number>;
  secret_refs: Record<string, string>;
  backend_identity: string | null;
  version: number;
  updated_at: string;
  /** The control plane's health (OV4a); tests and stories change it on the stored runner. */
  health: RunnerProfile['health'];
  last_seen: string | null;
  /** When an offline runner that starts again is ready; tests and stories set it. */
  starting_until?: string | null;
  running: number;
  max_running: number | null;
  /** OV4e: when draining began; `null` while the runner takes new threads. */
  draining_since: string | null;
  /** OV4e: when the runner was unpaired; `null` while it is live. */
  retired_at: string | null;
  /** OV4e: an unpaired runner whose accounts are not all signed out (`:unpair` again retries). */
  signout_pending: boolean;
}

interface MockRunners {
  runners: StoredRunner[];
  /** Every pairing, newest first (OV4b). A runner's `pairing` is its latest pending or confirmed one. */
  pairings: RunnerPairing[];
  /** Test toggle: the server has no `[threads.pairing] core_url`, so pairing answers `503 pairing_unavailable`. */
  pairingUnavailable: boolean;
  /** Test toggle: the server lacks `runner_binary_url`, `runner_binary_sha256` or `thread_image`, so the installer command is `null`. */
  installerUnavailable: boolean;
  /**
   * The stored `threads.default_runner` setting: a name, `null` for an explicit "none", and
   * `undefined` when it was never written (then an enabled `default` profile is the default).
   */
  instanceDefault: string | null | undefined;
  /** Project slug to the runner it uses by default. */
  projectDefaults: Map<string, string>;
  /** Runners a sandbox is pinned to: their backend settings cannot change. */
  pinned: Set<string>;
  writes: RunnerWrite[];
  /** Runner name to the names of the secrets stored for it (values are never kept: OS4b-5). */
  secrets: Map<string, Set<string>>;
  /** OV4e: while true an unpair leaves `signout_pending` set and a retry does not clear it. */
  signoutFails: boolean;
  /** Cloud runners (`runner-servers.ts`): the servers, and what makes a create answer differently. */
  servers: StoredServer[];
  /** The next id of a created server or its pairing. */
  serverSeq: number;
  /**
   * Test toggle: Wrapt runs on a computer with no stable address (`no_address`: DigitalOcean, AWS
   * and Kubernetes are offered, the link carries the dial), the operator set no cloud up
   * (`not_set_up`), or both (`no_address_not_set_up`).
   */
  cloudAvailability: 'all' | 'no_address' | 'not_set_up' | 'no_address_not_set_up';
  /** The joins of servers and Helm tokens made without a stable address, by token id. */
  joins: Map<string, RunnerJoin>;
  /**
   * Test toggle (the laptop visual captures): where Wrapt's dial of a server made from a computer
   * stands. A pasted address reads back in this state. `joined`: the dial gets through, and a
   * DigitalOcean server's runner is listed from the create on (so the fingerprint step finds it in
   * the list read then); any other state: such a server never pairs; `null`: as without a toggle.
   */
  joinDial: RunnerJoinState | null;
  /** Test toggle: the next DigitalOcean create is refused, or its server ends `failed`. */
  cloudError: 'reauth' | 'rate_limited' | 'unreachable' | 'failed' | null;
}

const maya = MOCK_USERS[0]?.user.id ?? '';
const tomId = MOCK_USERS[1]?.user.id ?? '';
const people = MOCK_USERS.slice(0, 3).map((u) => u.user.id);

const caps = (c: Partial<RunnerCapabilities>): RunnerCapabilities => ({
  isolation: null,
  persistence: null,
  snapshots: null,
  snapshot_kind: null,
  docker_in_thread: null,
  console: null,
  egress: null,
  reachability: null,
  guest_transport: null,
  secrets: null,
  image: null,
  max_session_hours: null,
  ...c,
});

/** The fingerprints of the mockup (`RNP_FP`): fictional keys. */
export const PAIRING_FINGERPRINTS = {
  a: 'SHA256:q3Vt9KxLm2Pa7WdE4nRb8ZcYh1UoGf5sJ0iT6vNx3Ak',
  b: 'SHA256:Hy7Zp0QwEr4Tn2LsAk9Xb6VcMd3JfUg8oIe1Ra5Nt7Yu',
  c: 'SHA256:Bw2Kd8RtMn5XqLc0HzVe7PsYa4GjFo9UiTr3Nb6Ek1Wp',
  d: 'SHA256:Jm4Vx8TqNc2Rb6WsLe0Pa9ZhYd5KgUo3FiXt7Ab1QnE',
  e: 'SHA256:Rt6Nw1KcPd9XbEq4MvLs2ZaHy8JgUo5FiTx3Ac7Bn0W',
} as const;
/** The only code the mock pairing accepts; any other answers `pairing_code_invalid`. */
export const MOCK_PAIRING_CODE = 'K7M2Q-9XW4P';
/** The code that answers `429 rate_limited` (as the mockup's 99999-99999). */
export const MOCK_LIMITED_CODE = '99999-99999';
/** The machines `:discover` finds (the mockup's `RNP_FOUND`). */
export const MOCK_FOUND_MACHINES = [
  {
    hostname: 'build-box',
    address: '192.168.1.40',
    port: 8097,
    fingerprint_hint: PAIRING_FINGERPRINTS.a.slice(0, 13),
  },
  {
    hostname: 'attic-server',
    address: '192.168.1.52',
    port: 8097,
    fingerprint_hint: PAIRING_FINGERPRINTS.b.slice(0, 13),
  },
] as const;

const pairingOf = (
  id: string,
  profile: string,
  state: RunnerPairing['state'],
  hostname: string,
  address: string,
  fingerprint: string,
  extra: Partial<RunnerPairing> = {},
): RunnerPairing => ({
  id,
  state,
  method: 'code',
  profile,
  adopting: false,
  fingerprint,
  hostname,
  address,
  kind: 'docker',
  backend_identity: `docker:daemon-${fingerprint.slice(7, 13).toLowerCase()}`,
  created_at: '2026-12-02T09:57:00.000Z',
  created_by: tomId,
  confirmed_at: null,
  confirmed_by: null,
  ...extra,
});

export const pairedRunner = (name: string, host: string, updated: string): StoredRunner => ({
  name,
  kind: 'docker',
  enabled: false,
  implicit: false,
  allowed_for: { mode: 'everyone', users: [] },
  cross_thread: 'shared',
  acknowledged_at: null,
  acknowledged_by: null,
  capabilities: caps({}),
  config: { host: `tcp://${host}:2376` },
  secret_refs: {},
  backend_identity: null,
  version: 1,
  updated_at: updated,
  health: 'disabled',
  last_seen: null,
  running: 0,
  max_running: null,
  draining_since: null,
  retired_at: null,
  signout_pending: false,
});

const stateFixture = (name: string, over: Partial<StoredRunner>): StoredRunner => ({
  name,
  kind: 'docker',
  enabled: true,
  implicit: false,
  allowed_for: { mode: 'everyone', users: [] },
  cross_thread: 'shared',
  acknowledged_at: '2026-11-25T10:00:00.000Z',
  acknowledged_by: maya,
  capabilities: caps({ isolation: 'vm', persistence: 'volume', snapshots: false, egress: 'open' }),
  config: { context: name },
  secret_refs: { host: `store:${name}-host` },
  backend_identity: null,
  version: 1,
  updated_at: '2026-11-26T10:00:00.000Z',
  health: 'online',
  last_seen: '2026-12-02T14:41:00.000Z',
  running: 0,
  max_running: null,
  draining_since: null,
  retired_at: null,
  signout_pending: false,
  ...over,
});

/** The runner profile of a cloud server's seed (`runner-servers-fixtures.ts`), shared with the temporary runners. */
export function cloudRunner(c: CloudProfileSeed): StoredRunner {
  return {
    ...pairedRunner(c.name, c.host, c.updatedAt),
    enabled: c.enabled,
    acknowledged_at: c.enabled ? c.updatedAt : null,
    acknowledged_by: c.enabled ? maya : null,
    capabilities: caps({
      isolation: 'vm',
      persistence: 'volume',
      snapshots: false,
      docker_in_thread: 'privileged-vm',
      console: 'tunnel',
      egress: 'open',
      reachability: 'forwarded',
      guest_transport: 'exec',
      secrets: 'tmpfs',
      image: 'oci',
    }),
    backend_identity: `docker:daemon-${c.name}`,
    health: c.retiredAt === null ? 'online' : 'offline',
    last_seen: c.retiredAt === null ? '2026-12-02T14:41:00.000Z' : null,
    running: c.running,
    max_running: c.retiredAt === null ? 2 : null,
    retired_at: c.retiredAt,
  };
}

function initial(): MockRunners {
  return {
    runners: [
      {
        name: 'default',
        kind: 'docker',
        enabled: true,
        implicit: true,
        allowed_for: { mode: 'everyone', users: [] },
        cross_thread: 'shared',
        acknowledged_at: '2026-11-18T10:00:00.000Z',
        acknowledged_by: maya,
        capabilities: caps({
          isolation: 'vm',
          persistence: 'volume',
          snapshots: true,
          snapshot_kind: 'copy',
          docker_in_thread: 'privileged-vm',
          console: 'tunnel',
          egress: 'open',
          reachability: 'lan',
          guest_transport: 'exec',
          secrets: 'tmpfs',
          image: 'oci',
        }),
        config: {},
        secret_refs: {},
        backend_identity: 'docker:daemon-6f2a91',
        version: 3,
        updated_at: '2026-11-18T10:00:00.000Z',
        health: 'online',
        last_seen: '2026-12-01T14:41:00.000Z',
        running: 2,
        max_running: 4,
        draining_since: null,
        retired_at: null,
        signout_pending: false,
      },
      {
        name: 'k8s-prod',
        kind: 'k8s',
        enabled: true,
        implicit: false,
        allowed_for: { mode: 'everyone', users: [] },
        cross_thread: 'isolated',
        acknowledged_at: null,
        acknowledged_by: null,
        capabilities: caps({
          isolation: 'userns',
          persistence: 'volume',
          snapshots: true,
          snapshot_kind: 'native',
          docker_in_thread: 'unprivileged',
          console: 'tunnel',
          egress: 'provider-allowlist',
          reachability: 'forwarded',
          guest_transport: 'dial-out',
          secrets: 'memory',
          image: 'oci',
        }),
        config: {
          context: 'prod',
          namespace: 'wrapt-threads',
          storage_class: 'fast-ssd',
          image_stable: 'registry.example/threads:1.4',
        },
        secret_refs: { kubeconfig: 'file:k8s-prod.kubeconfig' },
        backend_identity: 'k8s:prod.example/wrapt-threads',
        version: 5,
        updated_at: '2026-11-20T10:00:00.000Z',
        health: 'online',
        last_seen: '2026-12-01T14:41:00.000Z',
        running: 1,
        max_running: null,
        draining_since: null,
        retired_at: null,
        signout_pending: false,
      },
      {
        name: 'lab-docker',
        kind: 'docker',
        enabled: false,
        implicit: false,
        allowed_for: { mode: 'admins', users: [] },
        cross_thread: 'shared',
        acknowledged_at: null,
        acknowledged_by: null,
        capabilities: caps({}),
        config: { context: 'lab' },
        secret_refs: { host: 'store:lab-docker-host' },
        backend_identity: null,
        version: 1,
        updated_at: '2026-11-22T10:00:00.000Z',
        health: 'disabled',
        last_seen: null,
        running: 0,
        max_running: null,
        draining_since: null,
        retired_at: null,
        signout_pending: false,
      },
      {
        name: 'k8s-staging',
        kind: 'k8s',
        enabled: true,
        implicit: false,
        allowed_for: { mode: 'listed', users: people },
        cross_thread: 'isolated',
        acknowledged_at: null,
        acknowledged_by: null,
        capabilities: caps({
          isolation: 'userns',
          persistence: 'directory',
          snapshots: false,
          docker_in_thread: 'unprivileged',
          console: 'tunnel',
          egress: 'proxy',
          reachability: 'forwarded',
          guest_transport: 'dial-out',
          secrets: 'memory',
          image: 'oci',
          max_session_hours: 12,
        }),
        config: {
          context: 'staging',
          namespace: 'wrapt-threads',
          image_stable: 'registry.example/threads:1.4',
        },
        secret_refs: { kubeconfig: 'store:staging-kubeconfig' },
        backend_identity: 'k8s:staging.example/wrapt-threads',
        version: 2,
        updated_at: '2026-11-21T10:00:00.000Z',
        health: 'offline',
        last_seen: '2026-12-01T14:05:00.000Z',
        running: 0,
        max_running: null,
        draining_since: null,
        retired_at: null,
        signout_pending: false,
      },
      pairedRunner('attic-server', '192.168.1.52', '2026-12-02T09:57:00.000Z'),
      {
        ...pairedRunner('build-docker', '192.168.1.40', '2026-12-01T10:00:00.000Z'),
        backend_identity: 'docker:daemon-q3vt9k',
      },
      {
        ...pairedRunner('studio-mini', '192.168.1.61', '2026-12-02T08:30:00.000Z'),
        enabled: true,
        acknowledged_at: '2026-12-02T08:30:00.000Z',
        acknowledged_by: maya,
        backend_identity: 'docker:daemon-bw2kd8',
        health: 'online',
        last_seen: '2026-12-02T09:58:00.000Z',
        max_running: 2,
      },
      // The runners of the cloud servers of the mockup (`runner-servers-fixtures.ts`).
      ...CLOUD_PROFILE_SEEDS.map(cloudRunner),
      // OV4c: a machine whose runner is too old for Wrapt's link version, never connected.
      stateFixture('edge-arm', {
        health: 'never_seen',
        last_seen: null,
        capabilities: caps({}),
      }),
      // OV4c: a confirmed machine Wrapt cannot reach.
      {
        ...pairedRunner('garage-nuc', '192.168.1.73', '2026-12-02T08:40:00.000Z'),
        enabled: true,
        acknowledged_at: '2026-12-02T08:40:00.000Z',
        acknowledged_by: maya,
        backend_identity: 'docker:daemon-jm4vx8',
        health: 'offline',
        last_seen: '2026-12-02T09:20:00.000Z',
        max_running: 3,
      },
    ],
    pairings: [
      pairingOf(
        '019a0000-0000-7000-8000-0000000000a1',
        'attic-server',
        'pending',
        'attic-server',
        '192.168.1.52',
        PAIRING_FINGERPRINTS.b,
      ),
      pairingOf(
        '019a0000-0000-7000-8000-0000000000a2',
        'build-docker',
        'pending',
        'build-box',
        '192.168.1.40',
        PAIRING_FINGERPRINTS.a,
        { adopting: true, created_at: '2026-12-02T09:54:00.000Z', created_by: maya },
      ),
      pairingOf(
        '019a0000-0000-7000-8000-0000000000a3',
        'studio-mini',
        'confirmed',
        'studio-mini',
        '192.168.1.61',
        PAIRING_FINGERPRINTS.c,
        {
          created_at: '2026-12-02T08:20:00.000Z',
          confirmed_at: '2026-12-02T08:30:00.000Z',
          confirmed_by: maya,
          link: {
            direction: 'wrapt_dials',
            address: '192.168.1.61:8097',
            state: 'connected',
            update: null,
            changed_at: '2026-12-02T08:31:00.000Z',
          },
        },
      ),
      pairingOf(
        '019a0000-0000-7000-8000-0000000000a4',
        'edge-arm',
        'confirmed',
        'edge-arm',
        '192.168.1.64',
        PAIRING_FINGERPRINTS.d,
        {
          created_at: '2026-12-02T08:35:00.000Z',
          confirmed_at: '2026-12-02T08:45:00.000Z',
          confirmed_by: maya,
          link: {
            direction: 'wrapt_dials',
            address: '192.168.1.64:8097',
            state: 'version_refused',
            update: 'runner',
            changed_at: '2026-12-02T08:46:00.000Z',
          },
        },
      ),
      pairingOf(
        '019a0000-0000-7000-8000-0000000000a5',
        'garage-nuc',
        'confirmed',
        'garage-nuc',
        '192.168.1.73',
        PAIRING_FINGERPRINTS.e,
        {
          created_at: '2026-12-02T08:36:00.000Z',
          confirmed_at: '2026-12-02T08:40:00.000Z',
          confirmed_by: maya,
          link: {
            direction: 'wrapt_dials',
            address: '192.168.1.73:8097',
            state: 'unreachable',
            update: null,
            changed_at: '2026-12-02T09:21:00.000Z',
          },
        },
      ),
    ],
    pairingUnavailable: false,
    installerUnavailable: false,
    instanceDefault: undefined,
    projectDefaults: new Map([
      ['acme-web', 'k8s-prod'],
      ['halcyon', 'k8s-prod'],
      ['fernhill-tools', 'k8s-staging'],
    ]),
    pinned: new Set(['default']),
    writes: [],
    secrets: new Map([['k8s-staging', new Set(['staging-kubeconfig', 'previous-kubeconfig'])]]),
    signoutFails: false,
    servers: initialServers(),
    serverSeq: 100,
    cloudAvailability: 'all',
    joins: new Map(),
    joinDial: null,
    cloudError: null,
  };
}

export const mockRunners: MockRunners = initial();
const store = idempotencyStore();

/** Back to the runners of the mockup and the pairing fixtures (tests). */
export function resetMockRunners(): void {
  Object.assign(mockRunners, initial());
  store.clear();
}

/** The instance default as the server resolves it (`resolve::instance_default`). */
export function currentDefault(): string | null {
  const stored = mockRunners.instanceDefault;
  if (stored !== undefined) return stored;
  const fallback = mockRunners.runners.find((r) => r.name === 'default');
  return fallback?.enabled === true ? fallback.name : null;
}

/** The one state of a runner (OV4e, plan D1): retired, disabled, draining, then the lease. */
export function runnerStateOf(r: StoredRunner): RunnerState {
  if (r.retired_at !== null) return 'retired';
  if (!r.enabled) return 'disabled';
  if (r.draining_since !== null) return 'draining';
  if (r.health === 'never_seen') return 'never_seen';
  if (r.health === 'offline') return 'offline';
  if (r.max_running !== null && r.running >= r.max_running) return 'full';
  return 'online';
}

/**
 * The runners of `mockup/runners.js` that show the OV4e states, added to the base data (the four
 * runners of the mockup and the five pairing fixtures; tests and stories call it): `mac-mini` draining
 * with one thread running, `build-box` full (2/2) and `old-lab` unpaired with a sign-out still
 * pending. (`edge-arm`, never connected, has been in the base data since OV4c.)
 */
export function seedRunnerStates(): void {
  mockRunners.runners.push(
    stateFixture('mac-mini', {
      running: 1,
      max_running: 2,
      draining_since: '2026-12-02T14:02:00.000Z',
      version: 2,
    }),
    stateFixture('build-box', { running: 2, max_running: 2 }),
    stateFixture('old-lab', {
      enabled: false,
      health: 'offline',
      last_seen: null,
      retired_at: '2026-11-27T10:00:00.000Z',
      signout_pending: true,
      version: 4,
    }),
  );
}

const NAME = /^[a-z][a-z0-9-]{0,39}$/;
const SECRET_NAME = /^[a-z0-9][a-z0-9_-]{0,63}$/;
const MAX_SECRET_BYTES = 64 * 1024;
const STORE_REFERENCE = /^store:[a-z0-9][a-z0-9_-]{0,63}$/;
const ENV_REFERENCE = /^env:[A-Za-z_][A-Za-z0-9_]{0,127}$/;
const FILE_REFERENCE = /^file:[A-Za-z0-9_.\-/]{1,200}$/;
/** The server's `valid_reference`: env:NAME, store:NAME, or file:PATH with a relative, traversal-free path. */
const isReference = (value: string): boolean =>
  ENV_REFERENCE.test(value) ||
  STORE_REFERENCE.test(value) ||
  (FILE_REFERENCE.test(value) &&
    !value.startsWith('file:/') &&
    value
      .slice(5)
      .split('/')
      .every((part) => part !== '' && part !== '.' && part !== '..'));

const COUNTS = ['max_running', 'thread_memory_cap_mib', 'thread_cpu_cap'];
const COMMON_KEYS = [...COUNTS, 'zone', 'image_repository'];
const KIND_KEYS: Record<string, string[]> = {
  docker: ['host', 'socket', 'plane', 'guest_core_host', ...COMMON_KEYS],
  k8s: [
    'image_stable',
    'image_canary',
    'namespace',
    'context',
    'kubeconfig',
    'runtime',
    'storage_class',
    'snapshot_class',
    'service_account',
    'label_domain',
    'node_selector',
    'tolerations',
    ...COMMON_KEYS,
  ],
};

/** The server's `validate`: known keys, typed values, and what a kind cannot run without. */
function checkConfig(
  kind: string,
  config: Record<string, unknown>,
  refs: Record<string, string>,
): Response | null {
  for (const [key, value] of Object.entries(config)) {
    const pointer = `/config/${key}`;
    if (!(KIND_KEYS[kind] ?? []).includes(key))
      return invalid(pointer, 'This kind has no such setting.');
    if (COUNTS.includes(key)) {
      if (typeof value !== 'number' || !Number.isInteger(value) || value < 1)
        return invalid(pointer, 'Use a positive whole number.');
    } else if (key === 'runtime') {
      if (value !== 'sysbox' && value !== 'kata')
        return invalid(pointer, 'Use one of: sysbox, kata.');
    } else if (typeof value !== 'string' || value === '' || value.length > 512)
      return invalid(pointer, 'Use 1 to 512 characters.');
  }
  if (kind === 'k8s' && !('image_stable' in config))
    return invalid('/config/image_stable', 'A k8s profile needs a pinned image_stable.');
  if (kind === 'docker' && !('host' in config || 'socket' in config || 'host' in refs))
    return invalid('/config/host', 'A docker profile needs host, socket or a host reference.');
  return null;
}
const REF_NOTE =
  'Give a reference name such as env:NAME, file:NAME or store:NAME, not a secret value.';

const reason = (value: string) => ({ reason: value }) as unknown as Partial<ProblemDocument>;
const forbidden = () => problem(403, 'forbidden', 'This request was refused');
const notFound = () => problem(404, 'not_found', 'Runner not found');
const invalid = (pointer: string, message: string) =>
  problem(422, 'validation_failed', 'Invalid request', {
    detail: message,
    errors: [{ pointer, code: 'invalid', message }],
  });
const stepUp = (detail: string) =>
  problem(403, 'step_up_required', 'Confirm it is you', { detail });

/** The latest pending or confirmed pairing of a runner, as its profile shows it. */
function pairingSummary(name: string): RunnerPairingSummary | null {
  const latest = mockRunners.pairings.find(
    (p) => p.profile === name && (p.state === 'pending' || p.state === 'confirmed'),
  );
  return latest
    ? {
        id: latest.id,
        state: latest.state,
        fingerprint: latest.fingerprint,
        hostname: latest.hostname,
        confirmed_at: latest.confirmed_at ?? null,
        link: latest.link ?? null,
      }
    : null;
}

function view(r: StoredRunner): RunnerProfile {
  const shared = r.cross_thread === 'shared';
  return {
    ...serverRefOf(mockRunners.servers, r.name),
    pairing: pairingSummary(r.name),
    name: r.name,
    kind: r.kind,
    enabled: r.enabled,
    implicit: r.implicit,
    is_default: currentDefault() === r.name,
    project_override_count: [...mockRunners.projectDefaults.values()].filter((n) => n === r.name)
      .length,
    allowed_for: r.allowed_for,
    cross_thread: r.cross_thread,
    acknowledged: r.acknowledged_at !== null,
    acknowledged_at: r.acknowledged_at,
    acknowledged_by: r.acknowledged_by,
    acknowledgement_missing: shared && r.enabled && r.acknowledged_at === null,
    capabilities: r.capabilities,
    egress_badge: r.capabilities.egress ?? 'open',
    config: r.config as Record<string, never>,
    secret_refs: r.secret_refs as Record<string, never>,
    backend_identity: r.backend_identity,
    version: r.version,
    updated_at: r.updated_at,
    health: r.enabled ? r.health : 'disabled',
    last_seen: r.last_seen,
    starting_until: r.starting_until ?? null,
    running: r.running,
    max_running: r.max_running,
    state: runnerStateOf(r),
    draining_since: r.draining_since,
    retired_at: r.retired_at,
    signout_pending: r.signout_pending,
  };
}

/** A stored runner as a member picks it (`RunnerOption`): names and facts only. */
const option = (r: StoredRunner): RunnerOption => ({
  name: r.name,
  kind: r.kind,
  state: runnerStateOf(r),
  last_seen: r.last_seen,
  starting_until: r.starting_until ?? null,
  running: r.running,
  max_running: r.max_running,
});

/** A default as the viewer sees it, whatever its state (`RunnerRef`). */
function refOf(name: string | null | undefined, viewer: Authed): RunnerRef | null {
  const found = name ? mockRunners.runners.find((r) => r.name === name) : undefined;
  return found
    ? {
        name: found.name,
        state: runnerStateOf(found),
        last_seen: found.last_seen,
        starting_until: found.starting_until ?? null,
        allowed: mayName(found, viewer),
      }
    : null;
}

/** Whether `allowed_for` lets the viewer name the runner (an administrator passes every mode). */
function mayName(r: StoredRunner, viewer: Authed): boolean {
  if (roleOf(viewer) === 'admin' || r.allowed_for.mode === 'everyone') return true;
  return (
    r.allowed_for.mode === 'listed' && (r.allowed_for.users ?? []).includes(viewer.user.user.id)
  );
}

const respond = (r: StoredRunner, status = 200) =>
  HttpResponse.json(view(r), { status, headers: etag(r.version) });
const find = (name: string): StoredRunner | undefined =>
  mockRunners.runners.find((r) => r.name === decodeURIComponent(name));

function adminOnly(auth: Authed | Response): Authed | Response {
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin' ? auth : forbidden();
}

async function body(request: Request): Promise<unknown> {
  const text = await request.text();
  if (text === '') return undefined;
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return Symbol.for('invalid-json');
  }
}

/** A write: session and CSRF, administrators only, the log, and the `Idempotency-Key` replay. */
async function write(
  request: Request,
  run: (input: Record<string, unknown>, auth: Authed) => Response,
  redact = false,
): Promise<Response> {
  const auth = adminOnly(authenticateUnsafe(request));
  if (auth instanceof Response) return auth;
  const raw = await body(request);
  mockRunners.writes.push({
    method: request.method,
    path: new URL(request.url).pathname,
    idempotencyKey: request.headers.get('Idempotency-Key'),
    ifMatch: request.headers.get('If-Match'),
    // A secret value never reaches the log (OS4b-5).
    body: redact ? { value: '<redacted>' } : typeof raw === 'symbol' ? undefined : raw,
  });
  if (typeof raw === 'symbol' || (raw !== undefined && !object(raw)))
    return invalid('', 'The body must be a JSON object.');
  const input = raw ?? {};
  const user = auth.session.userId;
  const release = await store.lock(request, user);
  try {
    const replay = store.replay(request, user, input);
    if (replay) return replay;
    const response = run(input, auth);
    return response.ok ? store.remember(request, user, input, response) : response;
  } finally {
    release();
  }
}

/** The reference names of `value` (an object of setting to `env:NAME`/`file:NAME`), or the refusal. */
function referencesOf(value: unknown, kind: string): Record<string, string> | Response {
  if (value === undefined) return {};
  if (!object(value)) return invalid('/secret_refs', 'secret_refs must be an object.');
  const allowed = kind === 'k8s' ? 'kubeconfig' : 'host';
  const out: Record<string, string> = {};
  for (const [key, ref] of Object.entries(value)) {
    if (key !== allowed)
      return invalid(`/secret_refs/${key}`, `A ${kind} runner takes only ${allowed}.`);
    if (typeof ref !== 'string' || !isReference(ref))
      return invalid(`/secret_refs/${key}`, REF_NOTE);
    out[key] = ref;
  }
  return out;
}

const NEEDS_SIGN_IN = 'Sign in again to enable a runner.';

const retiredRefusal = () =>
  problem(409, 'conflict', 'This cannot be done now', {
    detail: 'This runner was unpaired.',
    ...reason('runner_retired'),
  });
const retired = (r: StoredRunner): boolean => r.retired_at !== null;

/** A default may not name an unpaired (`409 runner_retired`) or draining (`422 /name`) runner (plan D4). */
function unusableDefault(r: StoredRunner): Response | null {
  if (retired(r)) return retiredRefusal();
  if (r.draining_since !== null) return invalid('/name', 'Choose a runner that takes new threads.');
  return null;
}

export const runnerHandlers: HttpHandler[] = [
  http.get('/api/v1/admin/runners', () => {
    const auth = adminOnly(authenticate());
    if (auth instanceof Response) return auth;
    const list: RunnerList = {
      items: mockRunners.runners.map(view),
      instance_default: currentDefault(),
    };
    return HttpResponse.json(list, { headers: { 'Cache-Control': 'no-store' } });
  }),

  http.post('/api/v1/admin/runners', ({ request }) =>
    write(request, (input) => {
      const name = typeof input['name'] === 'string' ? input['name'] : '';
      if (!NAME.test(name))
        return invalid(
          '/name',
          'Use lowercase letters, digits and dashes, starting with a letter (up to 40).',
        );
      const kind = typeof input['kind'] === 'string' ? input['kind'] : '';
      if (kind !== 'docker' && kind !== 'k8s')
        return invalid('/kind', 'Only docker and k8s runners are available in this release.');
      if (find(name))
        return problem(409, 'conflict', 'This cannot be done now', {
          detail: 'A runner with that name exists.',
          ...reason('runner_name_taken'),
        });
      const refs = referencesOf(input['secret_refs'], kind);
      if (refs instanceof Response) return refs;
      const config = input['config'];
      if (config !== undefined && !object(config)) return invalid('/config', 'Use a JSON object.');
      const checked = checkConfig(kind, object(config) ? config : {}, refs);
      if (checked) return checked;
      const created: StoredRunner = {
        name,
        kind,
        enabled: input['enabled'] === true,
        implicit: false,
        allowed_for: { mode: 'everyone', users: [] },
        cross_thread: kind === 'docker' ? 'shared' : 'isolated',
        acknowledged_at: null,
        acknowledged_by: null,
        capabilities: caps({}),
        config: object(config)
          ? Object.fromEntries(
              Object.entries(config).filter(
                (e): e is [string, string | number] =>
                  typeof e[1] === 'string' || typeof e[1] === 'number',
              ),
            )
          : {},
        secret_refs: refs,
        backend_identity: null,
        version: 1,
        updated_at: new Date().toISOString(),
        health: 'never_seen',
        last_seen: null,
        running: 0,
        max_running: null,
        draining_since: null,
        retired_at: null,
        signout_pending: false,
      };
      mockRunners.runners.push(created);
      return respond(created, 201);
    }),
  ),

  http.get('/api/v1/admin/runners/:name', ({ params }) => {
    const auth = adminOnly(authenticate());
    if (auth instanceof Response) return auth;
    const found = find(String(params['name']));
    return found ? respond(found) : notFound();
  }),

  http.patch('/api/v1/admin/runners/:name', ({ params, request }) =>
    write(request, (input) => {
      const found = find(String(params['name']));
      if (!found) return notFound();
      if (retired(found)) return retiredRefusal();
      const expected = expectedVersion(request, input['expected_version']);
      if (expected instanceof Response) return expected;
      if (expected === undefined)
        return problem(428, 'precondition_required', 'Send If-Match with the version you read');
      if (expected !== found.version) return versionConflict(view(found));
      if (found.kind === 'unannounced')
        return invalid('/name', 'The control plane has not announced this profile yet.');
      const config = input['config'];
      // The settings that decide which backend the profile points at stay put while anything is
      // pinned to it (identity keys of the kind, and its secret reference).
      const identityKeys =
        found.kind === 'k8s' ? ['context', 'namespace'] : ['host', 'context', 'socket'];
      const secretKey = found.kind === 'k8s' ? 'kubeconfig' : 'host';
      const refPatch = input['secret_refs'];
      const moved =
        (object(config) &&
          identityKeys.some(
            (key) => key in config && (config[key] ?? undefined) !== found.config[key],
          )) ||
        (object(refPatch) &&
          secretKey in refPatch &&
          (refPatch[secretKey] ?? undefined) !== found.secret_refs[secretKey]);
      if (moved && mockRunners.pinned.has(found.name))
        return problem(409, 'conflict', 'This cannot be done now', {
          detail: 'A sandbox is pinned to this runner, so its backend cannot change.',
          ...reason('runner_identity_changed'),
        });
      if (moved) found.backend_identity = null;
      if (object(config)) {
        const next: Record<string, string | number> = Object.fromEntries(
          Object.entries(found.config).filter(([key]) => config[key] !== null),
        );
        for (const [key, value] of Object.entries(config))
          if (typeof value === 'string' || typeof value === 'number') next[key] = value;
        const checked = checkConfig(found.kind, next, found.secret_refs);
        if (checked) return checked;
        found.config = next;
      }
      if (object(input['secret_refs'])) {
        const merged = referencesOf(
          Object.fromEntries(
            Object.entries(input['secret_refs']).filter(([, value]) => value !== null),
          ),
          found.kind,
        );
        if (merged instanceof Response) return merged;
        const patched = input['secret_refs'];
        found.secret_refs = {
          ...Object.fromEntries(
            Object.entries(found.secret_refs).filter(([key]) => !(key in patched)),
          ),
          ...merged,
        };
      }
      const allowed = input['allowed_for'];
      if (object(allowed) && typeof allowed['mode'] === 'string')
        found.allowed_for = {
          mode: allowed['mode'] as AllowedFor['mode'],
          users: Array.isArray(allowed['users'])
            ? allowed['users'].filter((u): u is string => typeof u === 'string')
            : [],
        };
      found.version += 1;
      found.updated_at = new Date().toISOString();
      return respond(found);
    }),
  ),

  http.get('/api/v1/admin/runners/:name/secrets', ({ params }) => {
    const auth = adminOnly(authenticate());
    if (auth instanceof Response) return auth;
    const found = find(String(params['name']));
    if (!found) return notFound();
    const out = { names: [...(mockRunners.secrets.get(found.name) ?? [])].sort() };
    return HttpResponse.json(out, { headers: { 'Cache-Control': 'no-store' } });
  }),

  http.patch('/api/v1/admin/runners/:name/secrets/:secret', ({ params, request }) =>
    write(
      request,
      (input) => {
        const found = find(String(params['name']));
        if (!found) return notFound();
        if (mockState.stepUpRequired) return stepUp('Sign in again to change a secret.');
        const secret = decodeURIComponent(String(params['secret']));
        if (!SECRET_NAME.test(secret))
          return invalid(
            '/secret',
            'Use lowercase letters, digits, - and _, starting with a letter or digit (up to 64).',
          );
        const value = input['value'];
        if (typeof value !== 'string' || value === '')
          return invalid('/value', 'Give a value of 1 byte to 64 KiB.');
        if (new TextEncoder().encode(value).length > MAX_SECRET_BYTES)
          return invalid('/value', 'The value is longer than 64 KiB.');
        const names = mockRunners.secrets.get(found.name) ?? new Set<string>();
        names.add(secret);
        mockRunners.secrets.set(found.name, names);
        return new HttpResponse(null, { status: 204 });
      },
      true,
    ),
  ),

  http.delete('/api/v1/admin/runners/:name/secrets/:secret', ({ params, request }) =>
    write(request, () => {
      const found = find(String(params['name']));
      if (!found) return notFound();
      if (mockState.stepUpRequired) return stepUp('Sign in again to delete a secret.');
      mockRunners.secrets.get(found.name)?.delete(decodeURIComponent(String(params['secret'])));
      return new HttpResponse(null, { status: 204 });
    }),
  ),

  http.post('/api/v1/admin/runners/:name\\:enable', ({ params, request }) =>
    write(request, (input, auth) => {
      const found = find(String(params['name']));
      if (!found) return notFound();
      if (retired(found)) return retiredRefusal();
      // Enabling needs a recent sign-in for every runner; it also ends a drain (plan D5).
      if (mockState.stepUpRequired) return stepUp(NEEDS_SIGN_IN);
      const waiting = mockRunners.pairings.some(
        (p) => p.profile === found.name && p.state === 'pending' && !p.adopting,
      );
      if (waiting)
        return problem(409, 'conflict', 'This cannot be done now', {
          detail: 'Confirm the machine’s fingerprint first.',
          ...reason('runner_unconfirmed'),
        });
      const shared = found.cross_thread === 'shared';
      if (shared && found.acknowledged_at === null) {
        if (input['acknowledge'] !== true)
          return problem(409, 'conflict', 'This cannot be done now', {
            detail:
              'Threads of different people share this backend. Acknowledge that before enabling the runner.',
            ...reason('acknowledgement_required'),
          });
        found.acknowledged_at = new Date().toISOString();
        found.acknowledged_by = auth.session.userId;
      }
      found.enabled = true;
      // The first runner becomes the default while nobody ever chose one.
      if (mockRunners.instanceDefault === undefined && currentDefault() === null)
        mockRunners.instanceDefault = found.name;
      found.draining_since = null;
      found.version += 1;
      found.updated_at = new Date().toISOString();
      return respond(found);
    }),
  ),

  http.post('/api/v1/admin/runners/:name\\:disable', ({ params, request }) =>
    write(request, () => {
      const found = find(String(params['name']));
      if (!found) return notFound();
      // The server bumps the version on every call and leaves the stored default alone: a
      // disabled default stays the default (starts are refused) unless it was only derived.
      if (retired(found)) return retiredRefusal();
      found.enabled = false;
      found.draining_since = null;
      found.version += 1;
      found.updated_at = new Date().toISOString();
      return respond(found);
    }),
  ),

  http.post('/api/v1/admin/runners/:name\\:drain', ({ params, request }) =>
    write(request, () => {
      const found = find(String(params['name']));
      if (!found) return notFound();
      if (mockState.stepUpRequired) return stepUp('Sign in again to drain a runner.');
      if (retired(found)) return retiredRefusal();
      if (!found.enabled)
        return problem(409, 'conflict', 'This cannot be done now', {
          detail: 'Only an enabled runner can drain.',
          ...reason('runner_not_enabled'),
        });
      // Idempotent: draining twice keeps the first time.
      if (found.draining_since === null) {
        found.draining_since = new Date().toISOString();
        found.version += 1;
        found.updated_at = found.draining_since;
      }
      return respond(found);
    }),
  ),

  http.post('/api/v1/admin/runners/:name\\:unpair', ({ params, request }) =>
    write(request, () => {
      const found = find(String(params['name']));
      if (!found) return notFound();
      if (mockState.stepUpRequired) return stepUp('Sign in again to unpair a runner.');
      if (found.name === 'managed-local')
        return problem(409, 'conflict', 'This cannot be done now', {
          detail: 'The managed local runner has its own switch.',
          ...reason('runner_managed'),
        });
      if (retired(found)) {
        // Only a failed sign-out is retried.
        if (found.signout_pending && !mockRunners.signoutFails) found.signout_pending = false;
        return respond(found);
      }
      if (found.running > 0)
        return problem(409, 'conflict', 'This cannot be done now', {
          detail: `Drain it first: ${String(found.running)} ${found.running === 1 ? 'thread is' : 'threads are'} running`,
          ...reason('runner_in_use'),
        });
      found.retired_at = new Date().toISOString();
      found.enabled = false;
      found.draining_since = null;
      found.health = 'offline';
      found.signout_pending = mockRunners.signoutFails;
      found.version += 1;
      found.updated_at = found.retired_at;
      return respond(found);
    }),
  ),

  http.post('/api/v1/admin/runners\\:setDefault', ({ request }) =>
    write(request, (input) => {
      if (!('name' in input)) return invalid('/name', 'name is required; null clears the default.');
      const name = input['name'];
      if (name !== null && typeof name !== 'string') return invalid('/name', 'name must be text.');
      if (mockState.stepUpRequired) return stepUp('Sign in again to change the default runner.');
      if (name !== null) {
        const chosen = find(name);
        if (!chosen) return invalid('/name', 'Unknown runner profile.');
        const refused = unusableDefault(chosen);
        if (refused) return refused;
      }
      mockRunners.instanceDefault = name;
      const out: RunnerDefault = { name };
      return HttpResponse.json(out);
    }),
  ),

  http.post('/api/v1/admin/runners\\:setProjectDefault', ({ request }) =>
    write(request, (input) => {
      const project = input['project'];
      if (typeof project !== 'string' || project === '')
        return invalid('/project', 'project is required.');
      const name = input['name'] ?? null;
      if (name !== null && typeof name !== 'string') return invalid('/name', 'name must be text.');
      if (name === null) mockRunners.projectDefaults.delete(project);
      else {
        const chosen = find(name);
        if (!chosen) return invalid('/name', 'Unknown runner profile.');
        const refused = unusableDefault(chosen);
        if (refused) return refused;
        mockRunners.projectDefaults.set(project, name);
      }
      const out: ProjectRunnerDefault = {
        project: '019a0000-0000-7000-8000-000000000001',
        name,
      };
      return HttpResponse.json(out);
    }),
  ),

  http.get('/api/v1/threads/runners', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const key = new URL(request.url).searchParams.get('project');
    const slug = key === null ? undefined : mockProjectSlug(key);
    if (key !== null && slug === undefined) return notFound();
    const open = mockRunners.runners.filter((r) => r.enabled && !retired(r) && mayName(r, auth));
    const projectName = slug === undefined ? undefined : mockRunners.projectDefaults.get(slug);
    const choices: RunnerChoices = {
      items: open.map(option),
      instance_default: refOf(currentDefault(), auth),
      project_default: refOf(projectName, auth),
    };
    return HttpResponse.json(choices, { headers: { 'Cache-Control': 'no-store' } });
  }),
];

const NEEDS_PAIRING_SIGN_IN = 'Sign in again to change a pairing.';
const unavailable = () =>
  problem(503, 'unavailable', 'Pairing is not set up', {
    detail:
      'Pairing needs the address runners use to reach Wrapt. Set [threads.pairing] core_url on the server.',
    ...reason('pairing_unavailable'),
  });
const pairingById = (id: string): RunnerPairing | undefined =>
  mockRunners.pairings.find((p) => p.id === decodeURIComponent(id));
/** The server's `normalize`: case, spaces and dashes do not matter. */
const normalCode = (value: string): string => value.replace(/[\s-]/g, '').toUpperCase();

const AWAY_ADDRESS = 'down.example';

const cloudInit = (token: string): string =>
  [
    '#cloud-config',
    'write_files:',
    '  - path: /root/wrapt-pairing-token',
    "    permissions: '0600'",
    `    content: ${token}`,
    '  - path: /root/wrapt-install.sh',
    "    permissions: '0700'",
    '    encoding: b64',
    '    content: IyEvdXNyL2Jpbi9lbnYgYmFzaAo…',
    'runcmd:',
    '  - bash /root/wrapt-install.sh --runner --server https://wrapt.example --pairing-token-file /root/wrapt-pairing-token',
  ].join('\n');
const installCommand = (token: string): string =>
  [
    'curl -fsSL https://wrapt.example/runner/install.sh -o wrapt-install.sh',
    'sudo bash wrapt-install.sh --runner --server https://wrapt.example',
    `# It asks for the pairing token: ${token}`,
  ].join('\n');

/** What the server builds from `runner_binary_url`, `runner_binary_sha256` and `thread_image`. */
const MOCK_INSTALLER_COMMAND = [
  'curl -fsSL https://wrapt.example/runner/install.sh -o wrapt-install.sh &&',
  'sudo bash wrapt-install.sh --runner',
  '--release 0.1.0',
  `--thread-image registry.example/wrapt/thread@sha256:${'4be1c07a'.repeat(8)}`,
].join(' ');

/** The pairing routes of OV4b (ADR-0125): discover, pair by code, the token, list, confirm and cancel. */
export const pairingHandlers: HttpHandler[] = [
  http.post('/api/v1/admin/runner-pairings\\:discover', ({ request }) =>
    write(request, () => {
      const out: RunnerDiscovery = { machines: MOCK_FOUND_MACHINES.map((m) => ({ ...m })) };
      return HttpResponse.json(out, { headers: { 'Cache-Control': 'no-store' } });
    }),
  ),

  http.post('/api/v1/admin/runner-pairings', ({ request }) =>
    write(request, (input, auth) => {
      if (mockState.stepUpRequired) return stepUp(NEEDS_PAIRING_SIGN_IN);
      if (mockRunners.pairingUnavailable) return unavailable();
      const address = typeof input['address'] === 'string' ? input['address'].trim() : '';
      const code = typeof input['code'] === 'string' ? normalCode(input['code']) : '';
      if (address === '') return invalid('/address', 'Give the machine’s address.');
      if (code === '') return invalid('/code', 'Give the code the machine shows.');
      if (code === normalCode(MOCK_LIMITED_CODE))
        return problem(429, 'rate_limited', 'Too many attempts', {
          detail: 'Too many attempts; try again in 60 seconds.',
        });
      const host = address.split(':')[0] ?? address;
      if (host === AWAY_ADDRESS)
        return problem(502, 'bad_gateway', 'The machine could not be reached', {
          detail: 'The machine could not be reached at that address.',
          ...reason('machine_unreachable'),
        });
      if (code !== normalCode(MOCK_PAIRING_CODE))
        return problem(422, 'validation_failed', 'The code was not accepted', {
          detail: 'The pairing code was not accepted; check the code the machine shows.',
          ...reason('pairing_code_invalid'),
        });
      const found = MOCK_FOUND_MACHINES.find((m) => m.address === host);
      const hostname = found?.hostname ?? 'build-box';
      const fingerprint =
        found?.hostname === 'attic-server' ? PAIRING_FINGERPRINTS.b : PAIRING_FINGERPRINTS.a;
      const adopt =
        typeof input['adopt'] === 'string' && input['adopt'] !== '' ? input['adopt'] : null;
      const asked = typeof input['name'] === 'string' ? input['name'].trim() : '';
      if (adopt !== null && asked !== '')
        return invalid('/adopt', 'Give a name or a runner to adopt, not both.');
      const name = adopt ?? (asked === '' ? hostname : asked);
      if (!NAME.test(name))
        return invalid(
          '/name',
          'Use lowercase letters, digits and dashes, starting with a letter (up to 40).',
        );
      if (adopt !== null) {
        const target = find(adopt);
        if (target?.kind !== 'docker') return invalid('/adopt', 'Pick a Docker runner to replace.');
        if (retired(target)) return retiredRefusal();
        if (mockRunners.pairings.some((p) => p.profile === name && p.state === 'pending'))
          return problem(409, 'conflict', 'This cannot be done now', {
            detail: 'That runner already has a pairing waiting for confirmation.',
          });
      } else if (find(name))
        return problem(409, 'conflict', 'This cannot be done now', {
          detail: 'A runner with that name exists.',
          ...reason('runner_name_taken'),
        });
      const now = new Date().toISOString();
      const created = pairingOf(
        `019a0000-0000-7000-8000-${String(0xb00 + mockRunners.pairings.length).padStart(12, '0')}`,
        name,
        'pending',
        hostname,
        address,
        fingerprint,
        { adopting: adopt !== null, created_at: now, created_by: auth.session.userId },
      );
      if (adopt === null) mockRunners.runners.push(pairedRunner(name, host, now));
      mockRunners.pairings.unshift(created);
      return HttpResponse.json(created, {
        status: 201,
        headers: { 'Cache-Control': 'no-store' },
      });
    }),
  ),

  http.post('/api/v1/admin/runner-pairing-tokens', ({ request }) =>
    write(request, () => {
      if (mockState.stepUpRequired) return stepUp(NEEDS_PAIRING_SIGN_IN);
      if (mockRunners.pairingUnavailable) return unavailable();
      const token = 'wrpt_pair_7Kq2xV9mTn4Rb8Ld';
      const out: RunnerPairingToken = {
        token,
        expires_at: new Date(Date.now() + 60 * 60 * 1000).toISOString(),
        cloud_init: cloudInit(token),
        install_command: installCommand(token),
      };
      return HttpResponse.json(out, { status: 201, headers: { 'Cache-Control': 'no-store' } });
    }),
  ),

  http.get('/api/v1/admin/runner-pairing-installer', () => {
    const auth = adminOnly(authenticate());
    if (auth instanceof Response) return auth;
    const out: RunnerPairingInstaller = {
      install_command: mockRunners.installerUnavailable ? null : MOCK_INSTALLER_COMMAND,
    };
    return HttpResponse.json(out, { headers: { 'Cache-Control': 'no-store' } });
  }),

  http.get('/api/v1/admin/runner-pairings', () => {
    const auth = adminOnly(authenticate());
    if (auth instanceof Response) return auth;
    const out: RunnerPairingList = { pairings: mockRunners.pairings };
    return HttpResponse.json(out, { headers: { 'Cache-Control': 'no-store' } });
  }),

  http.post('/api/v1/admin/runner-pairings/:id\\:confirm', ({ params, request }) =>
    write(request, (input, auth) => {
      if (mockState.stepUpRequired) return stepUp(NEEDS_PAIRING_SIGN_IN);
      const found = pairingById(String(params['id']));
      if (!found) return problem(404, 'not_found', 'Pairing not found');
      if (typeof input['fingerprint'] !== 'string')
        return invalid('/fingerprint', 'Send the fingerprint you checked.');
      if (found.state !== 'pending')
        return problem(409, 'conflict', 'This cannot be done now', {
          detail: 'The pairing is not waiting for confirmation.',
          ...reason('pairing_not_pending'),
        });
      if (input['fingerprint'] !== found.fingerprint)
        return problem(409, 'conflict', 'This cannot be done now', {
          detail: 'The fingerprint does not match the one recorded for this pairing.',
          ...reason('fingerprint_mismatch'),
        });
      found.state = 'confirmed';
      found.confirmed_at = new Date().toISOString();
      found.confirmed_by = auth.session.userId;
      const profile = find(found.profile);
      if (profile) {
        profile.backend_identity = found.backend_identity;
        profile.version += 1;
        profile.updated_at = found.confirmed_at;
      }
      return HttpResponse.json(found, { headers: { 'Cache-Control': 'no-store' } });
    }),
  ),

  http.post('/api/v1/admin/runner-pairings/:id\\:cancel', ({ params, request }) =>
    write(request, () => {
      if (mockState.stepUpRequired) return stepUp(NEEDS_PAIRING_SIGN_IN);
      const found = pairingById(String(params['id']));
      if (!found) return problem(404, 'not_found', 'Pairing not found');
      if (found.state !== 'pending')
        return problem(409, 'conflict', 'This cannot be done now', {
          detail: 'The pairing is not waiting for confirmation.',
          ...reason('pairing_not_pending'),
        });
      found.state = 'cancelled';
      // A new profile that nothing references goes with its pairing; an adopted one stays.
      if (!found.adopting)
        mockRunners.runners = mockRunners.runners.filter((r) => r.name !== found.profile);
      return HttpResponse.json(found, { headers: { 'Cache-Control': 'no-store' } });
    }),
  ),
];
