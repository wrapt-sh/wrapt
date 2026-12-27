import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { MOCK_LIMA_RUNNER_KEY, type MockLimaScenario } from '@/mocks/lima-runner';
import { withThreadsWorld } from './story-world';

/*
 * Admin > Runners, the Lima VM on this computer (OV4i, mockup `rnLimaPanel`, `rnlSteps`,
 * `MODALS.rnlima`) over the mock Threads world. Each story picks one fixed scenario of the Lima
 * mock, so the panel does not move on while it is looked at. Fictional data only; light and dark
 * run through the same stories, with axe.
 */

const meta = {
  title: 'Threads/Lima VM panel',
  parameters: { layout: 'fullscreen' },
  // The scenario lives in localStorage, which the other stories share: forget it afterwards.
  beforeEach: () => () => {
    localStorage.removeItem(MOCK_LIMA_RUNNER_KEY);
  },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);
const panel = async () =>
  within(await body().findByRole('region', { name: 'Lima VM on this computer' }));

/** The runners screen with the Lima mock in the given scenario. */
const world = (scenario: MockLimaScenario) =>
  withThreadsWorld('/admin/threads.runners', {
    setup: () => {
      localStorage.setItem(MOCK_LIMA_RUNNER_KEY, scenario);
    },
  });

/** Off on a Mac that can do it: what the VM is, its sizes and Set up Lima. */
export const Off: Story = {
  decorators: [world('off')],
  play: async () => {
    const lima = await panel();
    await expect(await lima.findByRole('button', { name: 'Set up Lima' })).toBeVisible();
    await expect(lima.getByText('4 CPUs · 8 GB memory · 60 GB disk')).toBeVisible();
  },
};

/** Four steps done and the thread image being built. */
export const SettingUp: Story = {
  decorators: [world('setting_up')],
  play: async () => {
    const lima = await panel();
    await expect(await lima.findByRole('list', { name: 'Setup steps' })).toBeVisible();
    await expect(lima.getByText('Running · 4 min')).toBeVisible();
  },
};

/** The image step failed: the reason and Try again. */
export const Failed: Story = {
  decorators: [world('failed')],
  play: async () => {
    const lima = await panel();
    await expect(
      await lima.findByText('Put the thread image in the VM did not finish.'),
    ).toBeVisible();
    await expect(lima.getByRole('button', { name: 'Try again' })).toBeVisible();
  },
};

/** The runner stopped after setup: the reason and Turn off, not Try again. */
export const ControllerFailed: Story = {
  decorators: [world('controller_failed')],
  play: async () => {
    const lima = await panel();
    await expect(await lima.findByText('The runner stopped.')).toBeVisible();
    await expect(lima.getByRole('button', { name: 'Turn off' })).toBeVisible();
    await expect(lima.queryByRole('button', { name: 'Try again' })).toBeNull();
  },
};

/** The runner is on: Open runner and Turn off, and the table's state pill. */
export const Running: Story = {
  decorators: [world('running')],
  play: async () => {
    const lima = await panel();
    await expect(await lima.findByRole('button', { name: 'Open runner' })).toBeVisible();
    await expect(lima.getByRole('button', { name: 'Turn off' })).toBeVisible();
    await expect(
      within(await body().findByRole('row', { name: 'Open managed-lima' })).getByText('This Mac'),
    ).toBeVisible();
  },
};

/** Lima is not installed: a warning note with the server's sentence, and no button. */
export const LimaMissing: Story = {
  decorators: [world('lima_missing')],
  play: async () => {
    const lima = await panel();
    await expect(await lima.findByText(/Lima is not installed on this Mac/)).toBeVisible();
    await expect(lima.queryByRole('button', { name: 'Set up Lima' })).toBeNull();
  },
};

/** Not a Mac: one quiet line pointing to Add a machine. */
export const NotAMac: Story = {
  decorators: [world('unsupported_os')],
  play: async () => {
    const lima = await panel();
    await expect(await lima.findByText(/A Lima VM on this computer is for Macs/)).toBeVisible();
    await expect(lima.queryByRole('button')).toBeNull();
  },
};

/** The Set up Lima dialog: sizes, the warning and the acknowledgement; Set up waits for the box. */
export const SetUpDialog: Story = {
  decorators: [world('off')],
  play: async () => {
    const lima = await panel();
    await userEvent.click(await lima.findByRole('button', { name: 'Set up Lima' }));
    const dialog = within(await body().findByRole('dialog', { name: 'Set up Lima' }));
    await expect(dialog.getByLabelText('CPUs')).toHaveValue(4);
    await expect(dialog.getByText('An existing VM keeps its size.')).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'Set up' })).toBeDisabled();
  },
};
