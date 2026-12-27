import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { addBurstFixtures } from '@/mocks/runner-servers';
import { withThreadsWorld } from './story-world';

/*
 * Temporary runners on Admin > Runners (mockup `burst-runners.js`, its Preview card) over the mock
 * Threads world with the burst fixtures: the strip above the table, the drawer's Server section for
 * an idle, a busy and a released one, Remove, and Add a machine's temporary runner steps. Fictional
 * data only; light and dark run through the same stories, with axe.
 */

const meta = {
  title: 'Threads/Temporary runners',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const PAGE = '/admin/threads.runners';
const body = () => within(document.body);
const dialogOf = async (name: string) => within(await body().findByRole('dialog', { name }));
const world = () =>
  withThreadsWorld(PAGE, {
    setup: () => {
      addBurstFixtures();
    },
  });

const openDrawer = async (name: string) => {
  await userEvent.click(await body().findByRole('row', { name: `Open ${name}` }));
  return dialogOf(name);
};

/** The strip: an idle, a busy, a not-paired and an AWS server; the released and removed are not in it. */
export const Strip: Story = {
  decorators: [world()],
  play: async () => {
    const strip = within(await body().findByRole('region', { name: 'Temporary runners' }));
    await expect(strip.getByText('Idle for 3 h 12 min')).toBeVisible();
    await expect(strip.getByText('Busy: 2 threads')).toBeVisible();
    await expect(strip.getByText('Not paired yet')).toBeVisible();
    await expect(strip.getByText('The price is in your AWS account')).toBeVisible();
    await expect(strip.queryByText('burst-old')).toBeNull();
  },
};

/** An idle one: idle time, the cost with its basis and the Remove button. */
export const DrawerIdle: Story = {
  decorators: [world()],
  play: async () => {
    const drawer = await openDrawer('burst-1');
    await expect(await drawer.findByText('For 3 h 12 min')).toBeVisible();
    await expect(drawer.getByRole('button', { name: 'Remove temporary runner' })).toBeVisible();
  },
};

/** A busy one. */
export const DrawerBusy: Story = {
  decorators: [world()],
  play: async () => {
    const drawer = await openDrawer('burst-2');
    await expect(await drawer.findByText('2 threads')).toBeVisible();
  },
};

/** Released by hand: at least the cost so far, and the warning that charges continue. */
export const DrawerReleased: Story = {
  decorators: [world()],
  play: async () => {
    const drawer = await openDrawer('burst-rel-1');
    await expect(await drawer.findByText(/^At least \$0\.36/)).toBeVisible();
  },
};

/** Remove from the strip. */
export const RemoveDialog: Story = {
  decorators: [world()],
  play: async () => {
    const strip = within(await body().findByRole('region', { name: 'Temporary runners' }));
    await userEvent.click(strip.getByRole('button', { name: 'Remove burst-1' }));
    const dialog = await dialogOf('Remove burst-1’s server?');
    await expect(await dialog.findByLabelText('Type burst-1 to confirm')).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'Remove temporary runner' })).toBeDisabled();
  },
};

/** Add a machine > A temporary cloud runner: DigitalOcean or AWS. */
export const ProviderStep: Story = {
  decorators: [world()],
  play: async () => {
    await userEvent.click(await body().findByRole('button', { name: 'Add a machine' }));
    const choices = await dialogOf('Add a machine');
    const card = choices.getByRole('radio', { name: 'A temporary cloud runner' });
    await waitFor(() => expect(card).toBeEnabled());
    await userEvent.click(card);
    await userEvent.click(choices.getByRole('button', { name: 'Continue' }));
    const step = await dialogOf('Start a temporary runner');
    await expect(step.getAllByRole('radio')).toHaveLength(2);
  },
};

/** The DigitalOcean form in temporary mode, with the next free name. */
export const BurstForm: Story = {
  decorators: [world()],
  play: async () => {
    await userEvent.click(await body().findByRole('button', { name: 'Add a machine' }));
    const choices = await dialogOf('Add a machine');
    const card = choices.getByRole('radio', { name: 'A temporary cloud runner' });
    await waitFor(() => expect(card).toBeEnabled());
    await userEvent.click(card);
    await userEvent.click(choices.getByRole('button', { name: 'Continue' }));
    const step = await dialogOf('Start a temporary runner');
    await userEvent.click(step.getByRole('button', { name: 'Continue' }));
    const form = await dialogOf('Start a temporary runner');
    await form.findByRole('option', { name: 'New York 3 (nyc3)' });
    await waitFor(() =>
      expect(form.getByLabelText('Name')).toHaveAttribute('placeholder', 'burst-4'),
    );
  },
};
