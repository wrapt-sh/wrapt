import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, waitFor, within } from 'storybook/test';
import { BoardStoryProvider, storyCard, storyNow, storyZone } from './board-story';
import { DealCard } from './DealCard';

const meta = {
  title: 'Modules/CRM/Deal card',
  component: DealCard,
  args: { card: storyCard(), now: storyNow, zone: storyZone },
  decorators: [
    (Story) => (
      <BoardStoryProvider>
        <div className="m-6 max-w-xs rounded-md border border-line bg-surface px-3 py-2.5 text-fg shadow-sm">
          <Story />
        </div>
      </BoardStoryProvider>
    ),
  ],
} satisfies Meta<typeof DealCard>;
export default meta;
type Story = StoryObj<typeof meta>;

/** Name, owner, size and value, agent, next action and the counts. */
export const Open: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByText('$3,600/mo')).toBeVisible();
    await expect(canvas.getByText('Meeting · Tomorrow')).toBeVisible();
    await waitFor(async () => {
      await expect(canvas.getByRole('img', { name: 'Maya Lind' })).toBeVisible();
    });
  },
};

/** Due or overdue is red; a suggested action says so; existing customers carry a badge. */
export const OverdueSuggestedCustomer: Story = {
  args: {
    card: storyCard({
      existing_customer: true,
      customer_badge: 'Customer',
      next_action: { kind: 'follow_up', due: '2026-10-18', suggested: true, task_key: 'T-2' },
    }),
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByText('Follow-up · overdue, Sun, Oct 18')).toBeVisible();
    await expect(canvas.getByText('suggested')).toBeVisible();
    await expect(canvas.getByText('Customer')).toBeVisible();
  },
};

/** No seat count and no owner. */
export const SizeUnknown: Story = {
  args: {
    card: storyCard({ seats: null, value_cents: null, owner_id: null, next_action: null }),
  },
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByText('Size unknown')).toBeVisible();
  },
};

/** A lost card shows its reason in place of the next action. */
export const Lost: Story = {
  args: {
    card: storyCard({
      stage: 'lost',
      status: 'lost',
      value_cents: null,
      lost_reason: 'Building in-house',
    }),
  },
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByText('Building in-house')).toBeVisible();
  },
};

/** A new signal draws the mockup's `.sig` line under the meta line. */
export const WithSignal: Story = {
  args: {
    card: storyCard({
      signal: {
        id: '0192f3c0-0000-7000-8800-000000000001',
        source: 'web',
        text: 'Pricing page 3× and docs quickstart this week, 3 people',
      },
    }),
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.getByText('Pricing page 3× and docs quickstart this week, 3 people'),
    ).toBeVisible();
    await expect(canvas.getByTestId('signal-icon-web')).toBeVisible();
  },
};

/** A paying company: "N paid seats · $X MRR" in place of the quote line. */
export const Paying: Story = {
  args: {
    card: storyCard({ revenue: { currency: 'USD', mrr_cents: 144_000, seats: 24 } }),
  },
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByText('24 paid seats · $1,440 MRR')).toBeVisible();
  },
};
