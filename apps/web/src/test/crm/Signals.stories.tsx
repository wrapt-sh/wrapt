import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { mockCrm } from '@/mocks/crm';
import { withDrawerWorld } from './drawer-world';

/* The Signals tab over the mock CRM world (fictional data); axe runs in light and dark. */

const meta = {
  title: 'CRM/Signals',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);

/** Three new signals, the older ones after them, the "3 new" tab count. */
export const SignalsTab: Story = {
  decorators: [withDrawerWorld('/crm/signals')],
  play: async () => {
    await expect(await body().findByRole('heading', { name: 'Signals' })).toBeVisible();
    await expect(
      await body().findByText('Pricing page 3× and docs quickstart this week, 3 people'),
    ).toBeVisible();
    await expect(await body().findByRole('link', { name: /^Signals\s+3 new$/ })).toBeVisible();
    await expect(body().getAllByText('New')).toHaveLength(3);
    // The revenue signal of a paying company without an open deal: Follow-up is disabled.
    const row = (await body().findByText('Expansion +$1,500 MRR (120 → 150 seats)')).closest('li');
    await expect(
      within(row as HTMLElement).getByRole('button', { name: 'Follow-up' }),
    ).toHaveAttribute('aria-disabled', 'true');
  },
};

/** Nothing yet. */
export const NoSignals: Story = {
  decorators: [
    withDrawerWorld('/crm/signals', {
      setup: () => {
        mockCrm.signals = [];
      },
    }),
  ],
  play: async () => {
    await expect(await body().findByText('No signals yet.')).toBeVisible();
  },
};
