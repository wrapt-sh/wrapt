import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { mockRunners, seedRunnerStates } from '@/mocks/runners';
import { withThreadsWorld } from './story-world';

/*
 * Admin > Runners (OS4b-2, mockup `runnersBody`, `drawerRunner`, `MODALS.runner`) over the mock
 * Threads world: the table, the drawer of an acknowledged shared runner, the acknowledgement of
 * an unacknowledged one, the empty default and the New runner dialog. Fictional data only; light
 * and dark run through the same stories, with axe.
 */

const meta = {
  title: 'Threads/Runners',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);

/** The four runners with the default marker, override counts and egress badges. */
export const Table: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    await expect(await body().findByRole('row', { name: 'Open k8s-prod' })).toBeVisible();
    await expect(body().getByText('Provider allowlist')).toBeVisible();
    await expect(body().getByRole('button', { name: 'Add a machine' })).toBeVisible();
  },
};

/** No default: the warning above the table. */
export const NoDefault: Story = {
  decorators: [
    withThreadsWorld('/admin/threads.runners', {
      setup: () => {
        mockRunners.instanceDefault = null;
      },
    }),
  ],
  play: async () => {
    await expect(await body().findByText('No default runner.')).toBeVisible();
  },
};

/** Health (OV4a): online, offline with the last seen time, and a disabled runner. */
export const Health: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    const staging = within(await body().findByRole('row', { name: 'Open k8s-staging' }));
    await expect(staging.getByText('Offline')).toBeVisible();
    await expect(staging.getByText(/Last seen/)).toBeVisible();
    await expect(
      within(body().getByRole('row', { name: 'Open default' })).getByText('Online'),
    ).toBeVisible();
    await expect(
      within(body().getByRole('row', { name: 'Open lab-docker' })).getByText('Disabled'),
    ).toBeVisible();
  },
};

/** A runner no control plane has polled yet: Never connected, no last seen line. */
export const NeverConnected: Story = {
  decorators: [
    withThreadsWorld('/admin/threads.runners', {
      setup: () => {
        const staging = mockRunners.runners.find((r) => r.name === 'k8s-staging');
        if (staging) {
          staging.health = 'never_seen';
          staging.last_seen = null;
        }
      },
    }),
  ],
  play: async () => {
    const staging = within(await body().findByRole('row', { name: 'Open k8s-staging' }));
    await expect(staging.getByText('Never connected')).toBeVisible();
    await expect(staging.queryByText(/Last seen/)).toBeNull();
  },
};

/** The announced shared runner: acknowledged, with its capabilities and defaults. */
export const Drawer: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open default' }));
    const drawer = within(await body().findByRole('dialog', { name: 'default' }));
    await expect(await drawer.findByText('Maya Lind')).toBeVisible();
    await expect(drawer.getByRole('button', { name: 'Clear' })).toBeVisible();
  },
};

/** A disabled shared runner: the risk is acknowledged before it is enabled. */
export const DrawerAcknowledge: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open lab-docker' }));
    const drawer = within(await body().findByRole('dialog', { name: 'lab-docker' }));
    await userEvent.click(await drawer.findByRole('button', { name: 'Enable' }));
    await expect(await drawer.findByText('Acknowledge the risk first')).toBeVisible();
    await expect(drawer.getByRole('checkbox', { name: /I understand the risk/ })).toBeVisible();
  },
};

/** New runner: name, kind and a secret reference; created disabled. */
export const NewRunner: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    await userEvent.click(await body().findByRole('button', { name: 'Add a machine' }));
    const choices = within(await body().findByRole('dialog', { name: 'Add a machine' }));
    await userEvent.click(choices.getByRole('radio', { name: /^Advanced/ }));
    await userEvent.click(choices.getByRole('button', { name: 'Continue' }));
    const form = within(await body().findByRole('dialog', { name: 'Advanced' }));
    await expect(form.getByLabelText('Secret reference')).toBeVisible();
    await expect(
      form.getByText(
        'Your own Docker host or Kubernetes cluster. Created disabled. Enable it when it is ready.',
      ),
    ).toBeVisible();
  },
};

/** The Secrets section of a runner that stores its kubeconfig: Set, Rotate, Delete and an unreferenced name. */
export const DrawerSecrets: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open k8s-staging' }));
    const drawer = within(await body().findByRole('dialog', { name: 'k8s-staging' }));
    await expect(
      await drawer.findByRole('button', { name: 'Rotate staging-kubeconfig' }),
    ).toBeVisible();
    await expect(drawer.getByText('Not referenced')).toBeVisible();
  },
};

/** A referenced name nobody has set: Missing, with the warning. */
export const DrawerSecretMissing: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open lab-docker' }));
    const drawer = within(await body().findByRole('dialog', { name: 'lab-docker' }));
    await expect(await drawer.findByText('Missing')).toBeVisible();
    await expect(drawer.getByRole('button', { name: 'Set lab-docker-host' })).toBeVisible();
  },
};

/** The write-only dialog: a masked field, never prefilled. */
export const SecretDialog: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open lab-docker' }));
    const drawer = within(await body().findByRole('dialog', { name: 'lab-docker' }));
    await userEvent.click(await drawer.findByRole('button', { name: 'Set lab-docker-host' }));
    const dialog = within(await body().findByRole('dialog', { name: 'Set lab-docker-host' }));
    await expect(dialog.getByLabelText('Value')).toHaveValue('');
  },
};

/** Delete asks first and says which profile still names the secret. */
export const SecretDeleteConfirm: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open k8s-staging' }));
    const drawer = within(await body().findByRole('dialog', { name: 'k8s-staging' }));
    await userEvent.click(await drawer.findByRole('button', { name: 'Delete staging-kubeconfig' }));
    const dialog = within(
      await body().findByRole('dialog', { name: 'Delete staging-kubeconfig?' }),
    );
    await expect(dialog.getByText(/k8s-staging still names/)).toBeVisible();
  },
};

/** Add a machine: the machine shows a code; the found machines are listed under the address. */
export const AddMachine: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    await userEvent.click(await body().findByRole('button', { name: 'Add a machine' }));
    const choices = within(await body().findByRole('dialog', { name: 'Add a machine' }));
    await userEvent.click(choices.getByRole('button', { name: 'Continue' }));
    const form = within(await body().findByRole('dialog', { name: 'Add a machine' }));
    await userEvent.click(
      await form.findByRole('button', { name: 'Find machines on this network' }),
    );
    await expect(await form.findByRole('button', { name: /attic-server/ })).toBeVisible();
    await expect(form.getByLabelText('Pairing code')).toBeVisible();
  },
};

/** A new machine waiting for its fingerprint: the Pairing section, Enable held back. */
export const DrawerPairing: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open attic-server' }));
    const drawer = within(await body().findByRole('dialog', { name: 'attic-server' }));
    await expect(await drawer.findByRole('heading', { name: 'Pairing' })).toBeVisible();
    await expect(drawer.getByRole('button', { name: 'Confirm fingerprint' })).toBeVisible();
  },
};

/*
 * OV4e (mockup `rnStatePill`, `drawerRunner`, `MODALS.runnerdrain`, `MODALS.runnerunpair`): the
 * seven states with the extra runners of `seedRunnerStates`, the draining drawer, the Drain and
 * Unpair dialogs, and the read-only drawer of an unpaired runner.
 */
const withStates = (extra?: () => void) =>
  withThreadsWorld('/admin/threads.runners', {
    setup: () => {
      seedRunnerStates();
      extra?.();
    },
  });

/** Every state at once: Online 2/4, Full 2/2, Offline, Never connected, Disabled, Draining, Unpaired (last, faded). */
export const States: Story = {
  decorators: [withStates()],
  play: async () => {
    const row = async (name: string) =>
      within(await body().findByRole('row', { name: `Open ${name}` }));
    await expect((await row('default')).getByText('2/4')).toBeVisible();
    await expect((await row('mac-mini')).getByText('Draining')).toBeVisible();
    await expect((await row('edge-arm')).getByText('Never connected')).toBeVisible();
    await expect((await row('old-lab')).getByText('Unpaired')).toBeVisible();
  },
};

/** A runner at its cap: the Full pill with its slots, in the warning ink. */
export const Full: Story = {
  decorators: [withStates()],
  play: async () => {
    const full = within(await body().findByRole('row', { name: 'Open build-box' }));
    await expect(full.getByText('Full')).toBeVisible();
    await expect(full.getByText('2/2')).toBeVisible();
  },
};

/** A runner no control plane has polled: the outlined Never connected pill. */
export const NeverConnectedEdge: Story = {
  decorators: [withStates()],
  play: async () => {
    const edge = within(await body().findByRole('row', { name: 'Open edge-arm' }));
    await expect(edge.getByText('Never connected')).toBeVisible();
    await userEvent.click(edge.getByText('edge-arm'));
    const drawer = within(await body().findByRole('dialog', { name: 'edge-arm' }));
    await expect(await drawer.findByRole('button', { name: 'Drain' })).toBeVisible();
  },
};

/** The drawer of a draining runner: since when, how many threads run, Stop draining. */
export const DrawerDraining: Story = {
  decorators: [withStates()],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open mac-mini' }));
    const drawer = within(await body().findByRole('dialog', { name: 'mac-mini' }));
    await expect(await drawer.findByText(/Draining since .* · 1 running\./)).toBeVisible();
    await expect(drawer.getByRole('button', { name: 'Stop draining' })).toBeVisible();
  },
};

/** Drain asks first and says what it does to defaults and suspended threads. */
export const DrainDialog: Story = {
  decorators: [withStates()],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open k8s-prod' }));
    const drawer = within(await body().findByRole('dialog', { name: 'k8s-prod' }));
    await userEvent.click(await drawer.findByRole('button', { name: 'Drain' }));
    const dialog = within(await body().findByRole('dialog', { name: 'Drain k8s-prod?' }));
    await expect(dialog.getByText(/New threads cannot choose it/)).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'Drain runner' })).toBeVisible();
  },
};

/** Unpair of an idle runner that is still the instance default and a project default. */
export const UnpairDialog: Story = {
  decorators: [
    withStates(() => {
      mockRunners.instanceDefault = 'k8s-staging';
    }),
  ],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open k8s-staging' }));
    const drawer = within(await body().findByRole('dialog', { name: 'k8s-staging' }));
    await userEvent.click(await drawer.findByRole('button', { name: 'Unpair' }));
    const dialog = within(await body().findByRole('dialog', { name: 'Unpair k8s-staging?' }));
    await expect(dialog.getByText('It is the instance default.')).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'Unpair runner' })).toBeVisible();
  },
};

/** Unpair while threads still run on the runner: no button, "Drain it first". */
export const UnpairBlocked: Story = {
  decorators: [withStates()],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open k8s-prod' }));
    const drawer = within(await body().findByRole('dialog', { name: 'k8s-prod' }));
    await userEvent.click(await drawer.findByRole('button', { name: 'Unpair' }));
    const dialog = within(await body().findByRole('dialog', { name: 'Unpair k8s-prod?' }));
    await expect(dialog.getByText('Drain it first: 1 thread is running.')).toBeVisible();
    await expect(dialog.queryByRole('button', { name: 'Unpair runner' })).toBeNull();
  },
};

/** The read-only drawer of an unpaired runner whose sign-out is still pending: Retry sign-out. */
export const DrawerUnpaired: Story = {
  decorators: [withStates()],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open old-lab' }));
    const drawer = within(await body().findByRole('dialog', { name: 'old-lab' }));
    await expect(await drawer.findByText('Sign-out is pending.')).toBeVisible();
    await expect(drawer.getByRole('button', { name: 'Retry sign-out' })).toBeVisible();
    await expect(drawer.queryByRole('button', { name: 'Enable' })).toBeNull();
  },
};

/*
 * OV4c (mockup `rnLinkSub`, `drawerRunner`): the link between Wrapt and a paired machine. A problem
 * is one warning line under the state in the table, and the Connection and Link rows with a note in
 * the drawer; a connected link adds only the rows.
 */

/** A runner too old for Wrapt's link version: the line in the table, the note in the drawer. */
export const LinkVersionRefused: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    const row = within(await body().findByRole('row', { name: 'Open edge-arm' }));
    await expect(
      await row.findByText('Update this runner: it uses an older connection version'),
    ).toBeVisible();
    await userEvent.click(row.getByText('edge-arm'));
    const drawer = within(await body().findByRole('dialog', { name: 'edge-arm' }));
    await expect(await drawer.findByText('Wrapt dials')).toBeVisible();
    await expect(drawer.getByText('192.168.1.64:8097')).toBeVisible();
    await expect(drawer.getByText('Update this runner.')).toBeVisible();
    await expect(drawer.getByText(/Its threads wait until then\./)).toBeVisible();
  },
};

/** A machine Wrapt cannot reach: the address in the line, the port in the note. */
export const LinkUnreachable: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    const row = within(await body().findByRole('row', { name: 'Open garage-nuc' }));
    await expect(await row.findByText('Wrapt cannot reach 192.168.1.73:8097')).toBeVisible();
    await userEvent.click(row.getByText('garage-nuc'));
    const drawer = within(await body().findByRole('dialog', { name: 'garage-nuc' }));
    await expect(await drawer.findByText('Wrapt cannot reach 192.168.1.73:8097.')).toBeVisible();
    await expect(drawer.getByText(/and that port 8097 is open\./)).toBeVisible();
  },
};

/** A connected link: the Connection and Link rows, no line in the table and no note. */
export const LinkConnected: Story = {
  decorators: [withThreadsWorld('/admin/threads.runners')],
  play: async () => {
    const row = within(await body().findByRole('row', { name: 'Open studio-mini' }));
    await expect(await row.findByText('Online')).toBeVisible();
    await expect(row.queryByText(/Wrapt cannot reach|Update this runner/)).toBeNull();
    await userEvent.click(row.getByText('studio-mini'));
    const drawer = within(await body().findByRole('dialog', { name: 'studio-mini' }));
    await expect(await drawer.findByText('Connection')).toBeVisible();
    await expect(drawer.getByText('192.168.1.61:8097')).toBeVisible();
    await expect(drawer.getByText(/^Connected since \d{2}:\d{2}$/)).toBeVisible();
    await expect(drawer.queryByText(/Wrapt cannot reach|Update this runner/)).toBeNull();
  },
};
