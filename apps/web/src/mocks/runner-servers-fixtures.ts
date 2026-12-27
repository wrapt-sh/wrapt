import type {
  DigitalOceanChoices,
  ProfileWork,
  RunnerServer,
  RunnerServerRef,
} from '@wrapt/api-client/platform';

/*
 * The fixtures of the cloud runner mocks (`mockup/cloud-runners.js`): the servers of `CR_SERVERS`,
 * what each profile still holds (`CR_WORK`) and the DigitalOcean regions and sizes. Everything is
 * fictional. This file imports no other mock, so `runners.ts` can read it.
 */

/** The fingerprint a new server shows (the mockup's `CR_FP`). */
export const SERVER_FINGERPRINT = 'SHA256:Lm4Qe8TzWv1Xk6BnRa3YcHd9UoPs2JfGi7Ne0Ab5Tx';
/** The fixed clock of the mock servers, so every run is the same. */
export const SERVER_CLOCK = '2026-12-04T09:00:00.000Z';

/** The ids of the DigitalOcean accounts the options offer. */
export const ORG_CONNECTION_ID = '019b0000-0000-7000-8000-0000000000c1';
export const OWN_CONNECTION_ID = '019b0000-0000-7000-8000-0000000000c2';

/** The ids of the four fixture servers and the retired one. */
export const SERVER_IDS = {
  doBuild: '019b0000-0000-7000-8000-0000000000a1',
  awsCi: '019b0000-0000-7000-8000-0000000000a2',
  doAnn: '019b0000-0000-7000-8000-0000000000a3',
  doOld: '019b0000-0000-7000-8000-0000000000a4',
} as const;

/** A server the mock holds: the answer, what its profiles hold, and how it moves on. */
export interface StoredServer {
  view: RunnerServer;
  /** What each served profile still holds (the destroy check's `profiles`). */
  work: ProfileWork[];
  /** `true` for a server created through the mock: each `GET` of it moves it one step on. */
  advances: boolean;
  /** How many `GET`s of it have moved it on. */
  steps: number;
  /** The pairing the server's machine made, once it has one. */
  pairingId: string | null;
  /** A server that was asked to fail: its next step is `failed`. */
  willFail: boolean;
}

/** One served profile of the fixture servers, as `runners.ts` stores it. */
export interface CloudProfileSeed {
  name: string;
  host: string;
  enabled: boolean;
  running: number;
  retiredAt: string | null;
  updatedAt: string;
}

/** The five runner profiles the fixture servers serve (appended to the runners list). */
export const CLOUD_PROFILE_SEEDS: readonly CloudProfileSeed[] = [
  {
    name: 'do-build-1',
    host: '203.0.113.24',
    enabled: true,
    running: 1,
    retiredAt: null,
    updatedAt: '2026-11-28T10:00:00.000Z',
  },
  {
    name: 'do-build-2',
    host: '203.0.113.24',
    enabled: true,
    running: 0,
    retiredAt: null,
    updatedAt: '2026-11-29T10:00:00.000Z',
  },
  {
    name: 'aws-ci-1',
    host: '198.51.100.7',
    enabled: true,
    running: 0,
    retiredAt: null,
    updatedAt: '2026-12-01T10:00:00.000Z',
  },
  {
    name: 'do-ann-1',
    host: '203.0.113.58',
    enabled: true,
    running: 0,
    retiredAt: null,
    updatedAt: '2026-12-02T10:00:00.000Z',
  },
  {
    name: 'do-old-1',
    host: '203.0.113.9',
    enabled: false,
    running: 0,
    retiredAt: '2026-11-30T10:00:00.000Z',
    updatedAt: '2026-11-30T10:00:00.000Z',
  },
];

const confirmed = { state: 'confirmed', fingerprint: SERVER_FINGERPRINT } as const;
const ORG = { scope: 'org', label: 'Example Team (ops@example.com)' } as const;

/** The server fixtures: the mockup's `CR_SERVERS` with the people of the mock. */
export function initialServers(): StoredServer[] {
  const fixed = (view: RunnerServer, work: ProfileWork[]): StoredServer => ({
    view,
    work,
    advances: false,
    steps: 0,
    pairingId: null,
    willFail: false,
  });
  return [
    fixed(
      {
        id: SERVER_IDS.doBuild,
        name: 'do-build-1',
        provider: 'digitalocean',
        region: 'nyc3',
        size: 's-4vcpu-8gb',
        price_hourly: 0.071,
        state: 'running',
        public_ipv4: '203.0.113.24',
        connection: ORG,
        pairing: confirmed,
        profiles: ['do-build-1', 'do-build-2'],
        created_at: '2026-11-28T10:00:00.000Z',
        created_by: 'Tom Becker',
      },
      [
        {
          name: 'do-build-1',
          remaining: [
            {
              thread: 'TH-212',
              title: 'Fix the flaky ledger export test',
              owner: 'Maya Lind',
              kind: 'active',
              holds: ['machine', 'workspace'],
            },
            {
              thread: 'TH-208',
              title: 'Draft the onboarding email series',
              owner: 'Tom Becker',
              kind: 'active',
              holds: ['machine'],
            },
            {
              thread: 'TH-181',
              title: 'Tidy the release notes script',
              owner: 'Gwen Hart',
              kind: 'kept',
              holds: ['workspace', 'snapshot'],
            },
            {
              thread: 'TH-186',
              title: 'Check the invoice rounding',
              owner: 'Ines Moreau',
              kind: 'kept',
              holds: ['workspace', 'snapshot'],
            },
            {
              thread: 'TH-199',
              title: 'Sketch the pricing page copy',
              owner: 'Tom Becker',
              kind: 'kept',
              holds: ['workspace'],
            },
            {
              thread: 'TH-190',
              title: 'Archive the audit export',
              owner: 'Maya Lind',
              kind: 'held',
              holds: ['workspace'],
            },
          ],
          hidden: [{ count: 2, kind: 'kept' }],
        },
        {
          name: 'do-build-2',
          remaining: [
            {
              thread: 'TH-203',
              title: 'Try the new lint rules',
              owner: 'Gwen Hart',
              kind: 'kept',
              holds: ['workspace'],
            },
          ],
          hidden: [],
        },
      ],
    ),
    fixed(
      {
        id: SERVER_IDS.awsCi,
        name: 'aws-ci-1',
        provider: 'aws',
        region: 'eu-west-1',
        size: 't3.large',
        price_hourly: 0.083,
        state: 'running',
        public_ipv4: '198.51.100.7',
        connection: null,
        pairing: confirmed,
        profiles: ['aws-ci-1'],
        created_at: '2026-12-01T10:00:00.000Z',
        created_by: 'Gwen Hart',
        stack_url:
          'https://console.aws.example/cloudformation/home?region=eu-west-1#/stacks?filteringText=wrapt-server-aws-ci-1',
      },
      [
        {
          name: 'aws-ci-1',
          remaining: [
            {
              thread: 'TH-231',
              title: 'Rebuild the docs search index',
              owner: 'Priya Rao',
              kind: 'active',
              holds: ['machine', 'workspace'],
            },
            {
              thread: 'TH-225',
              title: 'Compare two index settings',
              owner: 'Priya Rao',
              kind: 'kept',
              holds: ['workspace', 'snapshot'],
            },
          ],
          hidden: [],
        },
      ],
    ),
    fixed(
      {
        id: SERVER_IDS.doAnn,
        name: 'do-ann-1',
        provider: 'digitalocean',
        region: 'fra1',
        size: 's-2vcpu-4gb',
        price_hourly: 0.036,
        state: 'running',
        public_ipv4: '203.0.113.58',
        connection: {
          scope: 'user',
          owner_name: 'Ines Moreau',
          label: 'Ines Moreau (ines@wrapt.example)',
        },
        pairing: confirmed,
        profiles: ['do-ann-1'],
        created_at: '2026-12-02T10:00:00.000Z',
        created_by: 'Ines Moreau',
      },
      [
        {
          name: 'do-ann-1',
          remaining: [
            {
              thread: 'TH-229',
              title: 'Port the invoice export to the new API',
              owner: 'Omar Haddad',
              kind: 'active',
              holds: ['machine', 'workspace'],
            },
            {
              thread: 'TH-227',
              title: 'Try the export on a copy',
              owner: 'Omar Haddad',
              kind: 'kept',
              holds: ['workspace', 'snapshot'],
            },
          ],
          hidden: [],
        },
      ],
    ),
    fixed(
      {
        id: SERVER_IDS.doOld,
        name: 'do-old-1',
        provider: 'digitalocean',
        region: 'ams3',
        size: 's-2vcpu-4gb',
        price_hourly: 0.036,
        state: 'destroyed',
        public_ipv4: '203.0.113.9',
        connection: ORG,
        pairing: confirmed,
        profiles: ['do-old-1'],
        created_at: '2026-11-12T10:00:00.000Z',
        created_by: 'Tom Becker',
        destroyed_at: '2026-11-30T10:00:00.000Z',
        destroyed_by: 'Tom Becker',
      },
      [{ name: 'do-old-1', remaining: [], hidden: [] }],
    ),
  ];
}

/** The `server` a runner profile carries: the live or finished server that serves it, if any. */
export function serverRefOf(
  servers: readonly StoredServer[],
  profile: string,
): { server: RunnerServerRef } | Record<string, never> {
  const found = servers.find((s) => s.view.profiles.includes(profile));
  return found
    ? {
        server: {
          id: found.view.id,
          provider: found.view.provider,
          state: found.view.state,
          ...(found.view.burst === true ? { burst: true } : {}),
        },
      }
    : {};
}

/** The regions of the mockup's `CR_DO_REGIONS`. */
export const DO_REGIONS: DigitalOceanChoices['regions'] = [
  { slug: 'nyc3', name: 'New York 3' },
  { slug: 'sfo3', name: 'San Francisco 3' },
  { slug: 'ams3', name: 'Amsterdam 3' },
  { slug: 'fra1', name: 'Frankfurt 1' },
];

const everywhere = DO_REGIONS.map((r) => r.slug);

/** The sizes of the mockup's `CR_DO_SIZES`. */
export const DO_SIZES: DigitalOceanChoices['sizes'] = [
  {
    slug: 's-2vcpu-4gb',
    vcpus: 2,
    memory_mb: 4096,
    disk_gb: 80,
    price_monthly: 24,
    price_hourly: 0.036,
    regions: everywhere,
  },
  {
    slug: 's-4vcpu-8gb',
    vcpus: 4,
    memory_mb: 8192,
    disk_gb: 160,
    price_monthly: 48,
    price_hourly: 0.071,
    regions: everywhere,
  },
  {
    slug: 's-8vcpu-16gb',
    vcpus: 8,
    memory_mb: 16384,
    disk_gb: 320,
    price_monthly: 96,
    price_hourly: 0.143,
    regions: everywhere,
  },
];

/** The size and region the mock's DigitalOcean refuses, so a test can reach that error. */
export const REFUSED_SIZE = { size: 's-8vcpu-16gb', region: 'nyc3' } as const;
export const REFUSED_MESSAGE = 'DigitalOcean does not offer this size in this region.';

/** The Helm line of the mockup for a runner name (the token is in a file, never in the line). */
export const helmLine = (name: string): string =>
  [
    `helm install wrapt-runner-${name} https://wrapt.example/runner/chart.tgz \\`,
    `  --namespace wrapt-runner-${name} --create-namespace \\`,
    '  --set server=https://wrapt.example \\',
    '  --set image=registry.example/wrapt/wrapt@sha256:4be1c07a9d \\',
    '  --set threadImage=registry.example/wrapt/thread@sha256:77c0e2d1b3 \\',
    '  --set-file pairingToken=wrapt-pairing-token',
  ].join('\n');

/** The Helm line on a Wrapt with no stable address: the link is a `LoadBalancer`, and there is no `server`. */
export const laptopHelmLine = (name: string): string =>
  [
    `helm install wrapt-runner-${name} http://localhost:8080/runner/chart.tgz \\`,
    `  --namespace wrapt-runner-${name} --create-namespace \\`,
    '  --set linkService=LoadBalancer \\',
    "  --set wraptKey='ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleWraptKey' \\",
    '  --set image=registry.example/wrapt/wrapt@sha256:4be1c07a9d \\',
    '  --set threadImage=registry.example/wrapt/thread@sha256:77c0e2d1b3 \\',
    '  --set-file pairingToken=wrapt-pairing-token',
  ].join('\n');

/*
 * The temporary runners of the mockup (`mockup/burst-runners.js`, OV5c): one idle, one busy, one
 * not paired yet, one on AWS without a price, one released by hand (still costing) and one
 * removed. They are not in `initialServers()`, so the permanent fixtures and their tests do not
 * change: `addBurstFixtures()` (`runner-servers.ts`) adds them. Their `usage` is fixed at
 * `BURST_AS_OF`.
 */

/** The server's clock in every burst `usage` (the mockup's 5 Dec, 15:14). */
export const BURST_AS_OF = '2026-12-05T15:14:00.000Z';

export const BURST_SERVER_IDS = {
  idle: '019b0000-0000-7000-8000-0000000000d1',
  busy: '019b0000-0000-7000-8000-0000000000d2',
  unpaired: '019b0000-0000-7000-8000-0000000000d3',
  aws: '019b0000-0000-7000-8000-0000000000d4',
  released: '019b0000-0000-7000-8000-0000000000d5',
  removed: '019b0000-0000-7000-8000-0000000000d6',
} as const;

/** The profiles the burst servers serve (the unpaired one has none yet). */
export const BURST_PROFILE_SEEDS: readonly CloudProfileSeed[] = [
  {
    name: 'burst-1',
    host: '203.0.113.61',
    enabled: true,
    running: 0,
    retiredAt: null,
    updatedAt: '2026-12-05T09:30:00.000Z',
  },
  {
    name: 'burst-2',
    host: '203.0.113.62',
    enabled: true,
    running: 2,
    retiredAt: null,
    updatedAt: '2026-12-05T11:50:00.000Z',
  },
  {
    name: 'burst-aws-1',
    host: '198.51.100.21',
    enabled: true,
    running: 0,
    retiredAt: null,
    updatedAt: '2026-12-05T14:00:00.000Z',
  },
  {
    name: 'burst-rel-1',
    host: '203.0.113.64',
    enabled: false,
    running: 0,
    retiredAt: '2026-12-05T08:00:00.000Z',
    updatedAt: '2026-12-05T08:00:00.000Z',
  },
  {
    name: 'burst-old',
    host: '203.0.113.9',
    enabled: false,
    running: 0,
    retiredAt: '2026-12-05T08:20:00.000Z',
    updatedAt: '2026-12-05T08:20:00.000Z',
  },
];

/** The six temporary servers, with what each shows (`usage`). */
export function burstServers(): StoredServer[] {
  const fixed = (view: RunnerServer): StoredServer => ({
    view: { burst: true, ...view },
    work: view.profiles.map((name) => ({ name, remaining: [], hidden: [] })),
    advances: false,
    steps: 0,
    pairingId: null,
    willFail: false,
  });
  const base = {
    provider: 'digitalocean',
    region: 'nyc3',
    connection: ORG,
    created_by: 'Maya Lind',
  } as const;
  return [
    fixed({
      ...base,
      id: BURST_SERVER_IDS.idle,
      name: 'burst-1',
      size: 's-4vcpu-8gb',
      price_hourly: 0.071,
      state: 'running',
      public_ipv4: '203.0.113.61',
      pairing: confirmed,
      profiles: ['burst-1'],
      created_at: '2026-12-05T09:10:00.000Z',
      usage: {
        as_of: BURST_AS_OF,
        busy_threads: 0,
        idle_since: '2026-12-05T12:02:00.000Z',
        cost_so_far: 0.43,
        cost_state: 'growing',
        price_hourly: 0.071,
      },
    }),
    fixed({
      ...base,
      id: BURST_SERVER_IDS.busy,
      name: 'burst-2',
      size: 's-2vcpu-4gb',
      price_hourly: 0.036,
      state: 'running',
      public_ipv4: '203.0.113.62',
      pairing: confirmed,
      profiles: ['burst-2'],
      created_at: '2026-12-05T11:30:00.000Z',
      usage: {
        as_of: BURST_AS_OF,
        busy_threads: 2,
        cost_so_far: 0.13,
        cost_state: 'growing',
        price_hourly: 0.036,
      },
    }),
    fixed({
      ...base,
      id: BURST_SERVER_IDS.unpaired,
      name: 'burst-3',
      region: 'ams3',
      size: 's-2vcpu-4gb',
      price_hourly: 0.036,
      state: 'running',
      public_ipv4: '203.0.113.63',
      pairing: null,
      profiles: [],
      created_at: '2026-12-05T15:02:00.000Z',
      usage: {
        as_of: BURST_AS_OF,
        cost_so_far: 0.007,
        cost_state: 'growing',
        price_hourly: 0.036,
      },
    }),
    fixed({
      id: BURST_SERVER_IDS.aws,
      name: 'burst-aws-1',
      provider: 'aws',
      region: 'eu-west-1',
      size: 't3.large',
      state: 'running',
      public_ipv4: '198.51.100.21',
      connection: null,
      pairing: confirmed,
      profiles: ['burst-aws-1'],
      created_at: '2026-12-05T13:40:00.000Z',
      created_by: 'Gwen Hart',
      stack_url:
        'https://console.aws.example/cloudformation/home?region=eu-west-1#/stacks?filteringText=wrapt-server-burst-aws-1',
      usage: {
        as_of: BURST_AS_OF,
        busy_threads: 0,
        idle_since: '2026-12-05T14:19:00.000Z',
      },
    }),
    fixed({
      ...base,
      id: BURST_SERVER_IDS.released,
      name: 'burst-rel-1',
      size: 's-4vcpu-8gb',
      price_hourly: 0.071,
      state: 'released',
      public_ipv4: '203.0.113.64',
      connection: {
        scope: 'user',
        owner_name: 'Ines Moreau',
        label: 'Ines Moreau (ines@wrapt.example)',
      },
      pairing: confirmed,
      profiles: ['burst-rel-1'],
      created_at: '2026-12-05T03:00:00.000Z',
      destroyed_at: '2026-12-05T08:00:00.000Z',
      destroyed_by: 'Maya Lind',
      usage: {
        as_of: BURST_AS_OF,
        cost_so_far: 0.36,
        cost_state: 'at_least',
        price_hourly: 0.071,
      },
    }),
    fixed({
      ...base,
      id: BURST_SERVER_IDS.removed,
      name: 'burst-old',
      region: 'ams3',
      size: 's-2vcpu-4gb',
      price_hourly: 0.036,
      state: 'destroyed',
      public_ipv4: '203.0.113.9',
      pairing: confirmed,
      profiles: ['burst-old'],
      created_at: '2026-12-04T16:00:00.000Z',
      destroyed_at: '2026-12-05T08:20:00.000Z',
      destroyed_by: 'Maya Lind',
      usage: {
        as_of: BURST_AS_OF,
        cost_so_far: 0.59,
        cost_state: 'final',
        price_hourly: 0.036,
      },
    }),
  ];
}
