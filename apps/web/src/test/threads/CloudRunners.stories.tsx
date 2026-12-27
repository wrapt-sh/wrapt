import type { Meta, StoryObj } from '@storybook/react-vite';
import type { RunnerPairing } from '@wrapt/api-client/platform';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { mockRunners } from '@/mocks/runners';
import {
  SERVER_CLOCK,
  SERVER_FINGERPRINT,
  type StoredServer,
} from '@/mocks/runner-servers-fixtures';
import { withThreadsWorld } from './story-world';

/*
 * Cloud runners on Admin > Runners (mockup `cloud-runners.js`, its Preview panel) over the mock
 * Threads world: Add a machine with its six choices, the DigitalOcean, AWS, other provider and
 * Kubernetes flows, Check the fingerprint for a cloud choice, Advanced, the drawer's Server
 * section, Destroy server in each of its states, the notes for servers that have not paired and
 * the unpair refusal. Fictional data only; light and dark run through the same stories, with axe.
 */

const meta = {
  title: 'Threads/Cloud runners',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const PAGE = '/admin/threads.runners';
const body = () => within(document.body);
const dialogOf = async (name: string) => within(await body().findByRole('dialog', { name }));
type Dialog = Awaited<ReturnType<typeof dialogOf>>;

/** Opens Add a machine, picks a card (enabled once the options are known) and goes on. */
const choose = async (title: string, heading: string): Promise<Dialog> => {
  await userEvent.click(await body().findByRole('button', { name: 'Add a machine' }));
  const choices = await dialogOf('Add a machine');
  const radio = choices.getByRole('radio', { name: title });
  await waitFor(() => expect(radio).toBeEnabled());
  await userEvent.click(radio);
  await userEvent.click(choices.getByRole('button', { name: 'Continue' }));
  return dialogOf(heading);
};

/** The paragraph whose whole text holds `text` (its parts may sit in several elements). */
const paragraph = (dialog: Dialog, text: string) =>
  dialog.getByText((_, element) => element?.tagName === 'P' && element.textContent.includes(text));
/** The note (a span) whose whole text holds `text`. */
const note = (dialog: Dialog, text: string) =>
  dialog.findByText(
    (_, element) => element?.tagName === 'SPAN' && element.textContent.includes(text),
  );

/** A new machine's pending pairing, as the machine's first call makes it. */
const addPending = (name: string, address: string) => {
  const pairing: RunnerPairing = {
    id: `019b0000-0000-7000-8000-${String(900 + mockRunners.pairings.length).padStart(12, '0')}`,
    state: 'pending',
    method: 'token',
    profile: name,
    adopting: false,
    fingerprint: SERVER_FINGERPRINT,
    hostname: name,
    address,
    kind: 'docker',
    backend_identity: `docker:daemon-${name}`,
    created_at: SERVER_CLOCK,
    created_by: null,
    confirmed_at: null,
    confirmed_by: null,
  };
  mockRunners.pairings.unshift(pairing);
};

const stored = (name: string): StoredServer => {
  const found = mockRunners.servers.find((s) => s.view.name === name);
  if (!found) throw new Error(name);
  return found;
};
/** Nothing is kept on the server and no thread runs on it. */
const clearWork = (name: string) => {
  const s = stored(name);
  s.work = s.view.profiles.map((profile) => ({ name: profile, remaining: [], hidden: [] }));
};
/** The threads are over, but the server keeps their workspaces and snapshots. */
const keepOnly = (name: string) => {
  const s = stored(name);
  s.work = s.work.map((w) => ({
    ...w,
    remaining: w.remaining.filter((r) => r.kind === 'kept'),
    hidden: [],
  }));
};
/** A server that has not paired, as Create server leaves it. */
const unpaired = (over: Partial<StoredServer['view']>): StoredServer => ({
  view: {
    id: '019b0000-0000-7000-8000-0000000000b1',
    name: 'do-new-1',
    provider: 'digitalocean',
    region: 'nyc3',
    size: 's-2vcpu-4gb',
    price_hourly: 0.036,
    state: 'creating',
    connection: { scope: 'org', label: 'Example Team (ops@example.com)' },
    profiles: [],
    created_at: SERVER_CLOCK,
    created_by: 'Maya Lind',
    ...over,
  },
  work: [],
  advances: false,
  steps: 0,
  pairingId: null,
  willFail: false,
});

const openDrawer = async (name: string) => {
  await userEvent.click(await body().findByRole('row', { name: `Open ${name}` }));
  return within(await body().findByRole('dialog', { name }));
};
const openDestroy = async (drawer: Dialog, name: string) => {
  await userEvent.click(await drawer.findByRole('button', { name: 'Destroy server' }));
  return dialogOf(name);
};

/** Add a machine: all seven choices, the first picked, everything available. */
export const AddChoices: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    await userEvent.click(await body().findByRole('button', { name: 'Add a machine' }));
    const choices = await dialogOf('Add a machine');
    await expect(choices.getByText('Where should threads run?')).toBeVisible();
    await expect(choices.getAllByRole('radio')).toHaveLength(7);
    await expect(choices.getByRole('radio', { name: 'A machine you control' })).toBeChecked();
    await waitFor(() => expect(choices.getByRole('radio', { name: 'AWS' })).toBeEnabled());
  },
};

/** Wrapt on a laptop: three cloud choices are on; Another cloud provider and the temporary runner are off, with the reason. */
export const AddChoicesNoAddress: Story = {
  decorators: [
    withThreadsWorld(PAGE, {
      setup: () => {
        mockRunners.cloudAvailability = 'no_address';
      },
    }),
  ],
  play: async () => {
    await userEvent.click(await body().findByRole('button', { name: 'Add a machine' }));
    const choices = await dialogOf('Add a machine');
    await waitFor(() => expect(choices.getAllByText('Not available')).toHaveLength(2));
    await expect(choices.getByRole('radio', { name: 'Another cloud provider' })).toBeDisabled();
    await expect(choices.getByRole('radio', { name: 'A temporary cloud runner' })).toBeDisabled();
    await expect(choices.getByRole('radio', { name: 'DigitalOcean' })).toBeEnabled();
    await expect(choices.getByRole('radio', { name: 'A machine you control' })).toBeEnabled();
  },
};

/** DigitalOcean: the company's account, a region, a size with its price. */
export const DigitalOceanForm: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    const form = await choose('DigitalOcean', 'DigitalOcean');
    await form.findByRole('option', { name: 'New York 3 (nyc3)' });
    await expect(form.getByLabelText('Account')).toBeVisible();
    await expect(form.getByText('$48 a month')).toBeVisible();
    await expect(form.getByRole('button', { name: 'Create server' })).toBeVisible();
  },
};

/** DigitalOcean after Create server: the three steps, the second one current. */
export const DigitalOceanProgress: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    const form = await choose('DigitalOcean', 'DigitalOcean');
    await form.findByRole('option', { name: 'New York 3 (nyc3)' });
    await userEvent.type(form.getByLabelText('Name'), 'do-build-3');
    await userEvent.click(form.getByRole('button', { name: 'Create server' }));
    const progress = await dialogOf('Creating do-build-3');
    await expect(await progress.findByText('Waiting for it to pair')).toBeVisible();
    await expect(progress.getByText('Close', { selector: 'button' })).toBeVisible();
  },
};

/** DigitalOcean refuses the size in that region: its sentence, and nothing was created. */
export const DigitalOceanRefused: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    const form = await choose('DigitalOcean', 'DigitalOcean');
    await form.findByRole('option', { name: 'New York 3 (nyc3)' });
    await userEvent.type(form.getByLabelText('Name'), 'do-build-3');
    await userEvent.click(form.getByRole('option', { name: /s-8vcpu-16gb/ }));
    await userEvent.click(form.getByRole('button', { name: 'Create server' }));
    await expect(
      await form.findByText('DigitalOcean does not offer this size in this region.'),
    ).toBeVisible();
    await expect(form.getByText(/Nothing was created\./)).toBeVisible();
  },
};

/** AWS: region, instance type and the name; Wrapt never gets access to the account. */
export const AwsForm: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    const form = await choose('AWS', 'AWS');
    await expect(form.getByLabelText('Region')).toHaveValue('eu-west-1');
    await expect(form.getByLabelText('Instance type')).toHaveValue('t3.large');
    await expect(form.getByText(/Wrapt never gets access to your AWS account\./)).toBeVisible();
    await expect(form.getByRole('button', { name: 'Open AWS' })).toBeVisible();
  },
};

/** AWS after Open AWS: the stack is created in the other tab; Wrapt waits for the pairing. */
export const AwsWaiting: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    window.open = (): null => null;
    const form = await choose('AWS', 'AWS');
    await userEvent.type(form.getByLabelText('Name'), 'aws-ci-2');
    await userEvent.click(form.getByRole('button', { name: 'Open AWS' }));
    const waiting = await dialogOf('AWS');
    await expect(await waiting.findByText('Waiting for it to pair')).toBeVisible();
    await expect(
      waiting.getByText('Waiting for the server to pair. The link works for 60 minutes.'),
    ).toBeVisible();
    await expect(waiting.getByRole('button', { name: 'Open AWS again' })).toBeVisible();
  },
};

/** Another cloud provider: the setup block with its one-time token, to paste at the provider. */
export const OtherProvider: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    const form = await choose('Another cloud provider', 'Another cloud provider');
    await userEvent.type(form.getByLabelText('Name'), 'hetzner-1');
    await userEvent.click(form.getByRole('button', { name: 'Create the setup block' }));
    await expect(await form.findByText(/#cloud-config/)).toBeVisible();
    await expect(
      form.getByText(
        'This one-time token works once and expires in 60 minutes. It is shown only now.',
      ),
    ).toBeVisible();
    await expect(form.getByRole('button', { name: 'I have pasted it' })).toBeVisible();
  },
};

/** A Kubernetes cluster: one Helm line, with the token in a file beside it. */
export const KubernetesCluster: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    const form = await choose('A Kubernetes cluster', 'A Kubernetes cluster');
    await userEvent.type(form.getByLabelText('Name'), 'k8s-build');
    await userEvent.click(form.getByRole('button', { name: 'Create the Helm command' }));
    await expect(await form.findByText(/helm install wrapt-runner-k8s-build/)).toBeVisible();
    await expect(form.getByText(/--set-file pairingToken=wrapt-pairing-token/)).toBeVisible();
    await expect(form.getByRole('button', { name: 'Download the token file' })).toBeVisible();
  },
};

/** Check the fingerprint for a cloud choice: the hint says where to read it at the provider. */
export const CloudFingerprint: Story = {
  decorators: [
    withThreadsWorld(PAGE, {
      setup: () => {
        addPending('hetzner-1', '192.0.2.30');
      },
    }),
  ],
  play: async () => {
    const form = await choose('Another cloud provider', 'Another cloud provider');
    await userEvent.type(form.getByLabelText('Name'), 'hetzner-1');
    await userEvent.click(form.getByRole('button', { name: 'Create the setup block' }));
    await form.findByText(/#cloud-config/);
    await userEvent.click(form.getByRole('button', { name: 'I have pasted it' }));
    const check = await dialogOf('Check the fingerprint');
    await expect(await check.findByText('hetzner-1 is paired but not enabled.')).toBeVisible();
    await expect(
      paragraph(
        check,
        'On the server, run sudo wrapt-sandbox runner status and check it shows exactly this fingerprint.',
      ),
    ).toBeVisible();
    await expect(check.getByRole('button', { name: 'Confirm and enable' })).toBeVisible();
  },
};

/** Advanced: the hand-entered runner form, with Back to the choices. */
export const AdvancedForm: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    const form = await choose(
      'Advanced: connect a Docker host or a Kubernetes cluster with your own settings',
      'Advanced',
    );
    await expect(form.getByLabelText('Secret reference')).toBeVisible();
    await expect(form.getByRole('button', { name: 'Back' })).toBeVisible();
  },
};

/** The drawer's Server section of a company DigitalOcean server. */
export const DrawerServer: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    const drawer = await openDrawer('do-build-1');
    const section = within(await drawer.findByRole('region', { name: 'Server' }));
    await expect(await section.findByText('Running')).toBeVisible();
    await expect(section.getByText('Example Team', { exact: false })).toBeVisible();
    await expect(section.getByRole('button', { name: 'Destroy server' })).toBeVisible();
  },
};

/** The retired runner of a destroyed server: the final state, no button. */
export const DrawerServerDestroyed: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    const drawer = await openDrawer('do-old-1');
    const section = within(await drawer.findByRole('region', { name: 'Server' }));
    await expect(await section.findByText('Destroyed', { selector: 'span' })).toBeVisible();
    await expect(section.queryByRole('button', { name: 'Destroy server' })).toBeNull();
  },
};

/** Destroy server while threads still run on it: End it first, no purge, Destroy disabled. */
export const DestroyBlockedByThread: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    const dialog = await openDestroy(
      await openDrawer('do-build-1'),
      'Destroy do-build-1’s server?',
    );
    await expect(await dialog.findByText('TH-212')).toBeVisible();
    await expect(dialog.getAllByText('End it first')).toHaveLength(2);
    await expect(dialog.getByRole('button', { name: 'Destroy server' })).toBeDisabled();
  },
};

/** Destroy server with only kept work left: Purge kept work is offered. */
export const DestroyBlockedByKeptWork: Story = {
  decorators: [
    withThreadsWorld(PAGE, {
      setup: () => {
        keepOnly('do-build-1');
      },
    }),
  ],
  play: async () => {
    const dialog = await openDestroy(
      await openDrawer('do-build-1'),
      'Destroy do-build-1’s server?',
    );
    await expect(await dialog.findByRole('button', { name: /^Purge kept work/ })).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'Destroy server' })).toBeDisabled();
  },
};

/** Destroy server with nothing left: the name is typed to confirm. */
export const DestroyClear: Story = {
  decorators: [
    withThreadsWorld(PAGE, {
      setup: () => {
        clearWork('do-build-1');
      },
    }),
  ],
  play: async () => {
    const dialog = await openDestroy(
      await openDrawer('do-build-1'),
      'Destroy do-build-1’s server?',
    );
    const field = await dialog.findByLabelText('Type do-build-1 to confirm');
    await expect(dialog.getByRole('button', { name: 'Destroy server' })).toBeDisabled();
    await userEvent.type(field, 'do-build-1');
    await expect(dialog.getByRole('button', { name: 'Destroy server' })).toBeEnabled();
  },
};

/** Another person's own DigitalOcean account: retire the runners here, delete the droplet by hand. */
export const DestroyOtherAccount: Story = {
  decorators: [
    withThreadsWorld(PAGE, {
      setup: () => {
        clearWork('do-ann-1');
      },
    }),
  ],
  play: async () => {
    const dialog = await openDestroy(
      await openDrawer('do-ann-1'),
      'Retire the runners on do-ann-1’s server?',
    );
    await expect(
      await note(dialog, 'Created with Ines Moreau’s own DigitalOcean account.'),
    ).toBeVisible();
    await expect(dialog.getByRole('link', { name: 'Open DigitalOcean' })).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'Retire the runners' })).toBeDisabled();
  },
};

/** An AWS server: Wrapt cannot delete it; retire the runners and delete the stack by hand. */
export const DestroyAws: Story = {
  decorators: [
    withThreadsWorld(PAGE, {
      setup: () => {
        clearWork('aws-ci-1');
      },
    }),
  ],
  play: async () => {
    const dialog = await openDestroy(
      await openDrawer('aws-ci-1'),
      'Retire the runners on aws-ci-1’s server?',
    );
    await expect(await note(dialog, 'Wrapt cannot delete an AWS server.')).toBeVisible();
    await expect(dialog.getByRole('link', { name: 'Open the AWS stack list' })).toBeVisible();
  },
};

/** Servers that have not paired: creating, up but not paired, failed. */
export const UnpairedServers: Story = {
  decorators: [
    withThreadsWorld(PAGE, {
      setup: () => {
        mockRunners.servers.push(
          unpaired({ state: 'creating' }),
          unpaired({
            id: '019b0000-0000-7000-8000-0000000000b2',
            name: 'do-new-2',
            state: 'running',
            pairing: null,
            public_ipv4: '203.0.113.77',
          }),
          unpaired({
            id: '019b0000-0000-7000-8000-0000000000b3',
            name: 'do-new-3',
            state: 'failed',
            error: 'DigitalOcean did not create the server',
          }),
        );
      },
    }),
  ],
  play: async () => {
    await expect(
      await body().findByText(
        'Creating do-new-1 at DigitalOcean. The runner appears in the list once it pairs.',
      ),
    ).toBeVisible();
    await expect(await body().findByText(/do-new-2 is up at DigitalOcean/)).toBeVisible();
    await expect(await body().findByText(/do-new-3 was not created\./)).toBeVisible();
  },
};

/** Unpair while the server still holds work: the refusal, with the way to Destroy server. */
export const UnpairRefused: Story = {
  decorators: [withThreadsWorld(PAGE)],
  play: async () => {
    const drawer = await openDrawer('do-build-2');
    await userEvent.click(await drawer.findByRole('button', { name: 'Unpair' }));
    const dialog = await dialogOf('Unpair do-build-2?');
    await expect(
      await note(
        dialog,
        'This runner’s server still holds work. Purge it from Destroy server, or end the threads first.',
      ),
    ).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'Open Destroy server' })).toBeVisible();
    await expect(dialog.queryByRole('button', { name: 'Unpair runner' })).toBeNull();
  },
};
