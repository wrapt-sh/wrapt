import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { withLoopsWorld } from './story-world';

/* The loop dialog over the mock Loops world (fictional data), in light and dark with axe. */

const meta = {
  title: 'Loops/Dialog',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);
const dialog = async () => within(await body().findByRole('dialog', { name: 'New loop' }));

/** An empty custom loop: the mockup's dialog with its defaults. */
export const NewCustom: Story = {
  decorators: [withLoopsWorld('/loops/L-2?new=1')],
  play: async () => {
    const d = await dialog();
    await expect(await d.findByRole('button', { name: 'Weekly work digest' })).toBeVisible();
    await expect(d.getByRole('radio', { name: /On a schedule/ })).toBeChecked();
    await expect(d.queryByRole('group', { name: 'It can read' })).toBeNull();
    await expect(d.getByRole('group', { name: 'It can write' })).toBeVisible();
  },
};

/** The digest template: its reads, writes and results are read-only, its inputs appear. */
export const FromTemplate: Story = {
  decorators: [withLoopsWorld('/loops/L-2?new=1&template=weekly_digest')],
  play: async () => {
    const d = await dialog();
    await waitFor(async () => {
      await expect(d.getByRole('textbox', { name: 'Name' })).toHaveValue('Weekly work digest');
    });
    await expect(d.getByRole('combobox', { name: 'Notes space' })).toBeVisible();
    await expect(d.getByRole('spinbutton', { name: 'Period in days' })).toHaveValue(7);
  },
};

/** A VM loop: the Agent and Project controls appear, and a custom schedule previews its next fires. */
export const VmWithCustomSchedule: Story = {
  decorators: [withLoopsWorld('/loops/L-2?new=1')],
  play: async () => {
    const d = await dialog();
    await userEvent.click(d.getByRole('radio', { name: 'VM' }));
    await expect(d.getByRole('radiogroup', { name: 'Agent' })).toBeVisible();
    await expect(d.getByRole('combobox', { name: 'Project' })).toBeVisible();
    await userEvent.click(d.getByRole('combobox', { name: 'When' }));
    await userEvent.click(await body().findByRole('option', { name: 'Custom schedule…' }));
    await userEvent.type(d.getByRole('textbox', { name: 'Cron pattern' }), '15 7 * * 2');
    await expect(await d.findByRole('list', { name: 'Next fires' })).toBeVisible();
  },
};

/** The empty name is refused with the field's own message. */
export const EmptyNameRefused: Story = {
  decorators: [withLoopsWorld('/loops/L-2?new=1')],
  play: async () => {
    const d = await dialog();
    await userEvent.click(d.getByRole('button', { name: 'Create loop' }));
    await expect(await d.findByText('Name the loop to create it')).toBeVisible();
  },
};

/** Edit: the loop's own definition, saved as a draft. */
export const Edit: Story = {
  decorators: [withLoopsWorld('/loops/L-2')],
  play: async () => {
    await userEvent.click(await body().findByRole('button', { name: 'More actions' }));
    await userEvent.click(await body().findByRole('menuitem', { name: 'Edit' }));
    const d = within(await body().findByRole('dialog', { name: 'Edit loop' }));
    await expect(d.getByRole('textbox', { name: 'Name' })).toHaveValue('Enrich paying customers');
    await expect(d.getByRole('button', { name: 'Save draft' })).toBeEnabled();
  },
};
