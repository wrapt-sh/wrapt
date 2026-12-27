import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, fn, screen } from 'storybook/test';
import { OutdatedClient } from './OutdatedClient';

const meta = {
  title: 'Shell/OutdatedClient',
  component: OutdatedClient,
  args: { onReload: fn() },
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof OutdatedClient>;
export default meta;

type Story = StoryObj<typeof meta>;

/** Full-screen blocking prompt; Reload has focus. */
export const Required: Story = {
  play: async () => {
    await expect(screen.getByRole('alertdialog', { name: 'Reload to continue' })).toBeVisible();
    await expect(screen.getByRole('button', { name: 'Reload' })).toHaveFocus();
  },
};
