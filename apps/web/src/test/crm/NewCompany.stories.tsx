import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { withDrawerWorld } from './drawer-world';

/* The New company dialog over the mock CRM world (fictional data). */

const meta = {
  title: 'CRM/New company',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);
const dialog = async () => within(await body().findByRole('dialog', { name: 'New company' }));

/** The mockup's compact modal: name, website, the Stage, Owner and Seats pills, Cancel and Add company. */
export const Dialog: Story = {
  decorators: [withDrawerWorld('/crm?new=1')],
  play: async () => {
    const d = await dialog();
    await expect(d.getByLabelText('Company name')).toBeVisible();
    await expect(d.getByLabelText('Website')).toBeVisible();
    await expect(d.getByRole('button', { name: 'Stage: Inbound' })).toBeVisible();
    await expect(d.getByRole('button', { name: 'Seats: not set' })).toBeVisible();
    await expect(d.getByRole('button', { name: 'Add company' })).toBeVisible();
  },
};

/** A website already in the CRM is answered while typing. */
export const AlreadyInTheCrm: Story = {
  decorators: [withDrawerWorld('/crm?new=1')],
  play: async () => {
    const d = await dialog();
    await userEvent.type(d.getByLabelText('Website'), 'kestrel-robotics.example');
    await expect(await d.findByText('Already in the CRM as')).toBeVisible();
    await expect(d.getByRole('button', { name: 'Open' })).toBeVisible();
  },
};

/** "+ Add" in a column opens the dialog for that stage. */
export const ForAStage: Story = {
  decorators: [withDrawerWorld('/crm?new=1&stage=demo')],
  play: async () => {
    const d = await dialog();
    await expect(d.getByRole('button', { name: 'Add company' })).toBeVisible();
  },
};
