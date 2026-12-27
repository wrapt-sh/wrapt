import { mockRunners } from './runners';

/*
 * The switches of the laptop visual captures (OV4d2, `visual/laptop-runners.visual.ts`; mockup
 * `laptop-servers.js`). `startMockWorker` reads `localStorage['wrapt.mock.cloud']` and
 * `['wrapt.mock.join']` and passes them here; with neither set, nothing changes, so the default
 * mock world, every other capture and every request list stay as they are.
 */

/** The port of the link that DigitalOcean's firewall opens on a server made from a computer. */
const LINK_PORT = 8097;
const CLOUDS = ['no_address', 'no_address_not_set_up'] as const;
const DIALS = ['waiting', 'unreachable', 'refused', 'joined', 'expired'] as const;

const isOneOf = <T extends string>(list: readonly T[], value: string | null): value is T =>
  value !== null && (list as readonly string[]).includes(value);

/**
 * `cloud`: Wrapt runs on a computer with no stable address (`no_address`), with the operator's
 * settings missing too (`no_address_not_set_up`). do-build-1 and do-ann-1 were then made from it
 * (DigitalOcean's firewall opens one port; the drawer's Firewall row), and do-ann-1, in another
 * person's account, holds no work, so its Destroy dialog shows the manual text with the firewall.
 * `join`: where Wrapt's dial stands (`MockRunners.joinDial`), for the DigitalOcean progress held on
 * Connecting to the server, its fingerprint step with the runner found (`joined`) and each answer
 * of the address step. Unknown values are ignored.
 */
export function seedMockLaptopWrapt(cloud: string | null, join: string | null): void {
  if (!isOneOf(CLOUDS, cloud)) return;
  mockRunners.cloudAvailability = cloud;
  for (const server of mockRunners.servers) {
    const name = server.view.name;
    if (name !== 'do-build-1' && name !== 'do-ann-1') continue;
    server.view = { ...server.view, firewall_port: LINK_PORT };
    if (name === 'do-ann-1')
      server.work = server.view.profiles.map((profile) => ({
        name: profile,
        remaining: [],
        hidden: [],
      }));
  }
  if (isOneOf(DIALS, join)) mockRunners.joinDial = join;
}
