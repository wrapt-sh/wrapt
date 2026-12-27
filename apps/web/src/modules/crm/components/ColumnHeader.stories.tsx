import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { BoardStoryProvider } from './board-story';
import { ColumnHeader } from './ColumnHeader';

const meta = {
  title: 'Modules/CRM/Column header',
  component: ColumnHeader,
  decorators: [
    (Story) => (
      <BoardStoryProvider>
        <div className="m-6 w-64 bg-bg text-fg">
          <Story />
        </div>
      </BoardStoryProvider>
    ),
  ],
} satisfies Meta<typeof ColumnHeader>;
export default meta;
type Story = StoryObj<typeof meta>;

const openColumn = {
  column: {
    key: 'demo',
    name: 'Demo',
    kind: 'open',
    count: 2,
    value_cents: 510_000,
    total_cents: 510_000,
    weighted_cents: 280_500,
    one_time_cents: 250_000,
    without_value: 1,
  },
  winPercent: 55,
} as const;

/** Name, count and the monthly total with its tooltip; below, the win probability, weighted, one-time and unvalued cards. */
export const Open: Story = {
  args: openColumn,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('heading', { name: 'Demo 2' })).toBeVisible();
    await expect(canvas.getByText('55% win')).toBeVisible();
    await expect(canvas.getByText('$2,805/mo weighted')).toBeVisible();
    await expect(canvas.getByText('$2,500 one-time')).toBeVisible();
    await expect(canvas.getByText('1 without a value')).toBeVisible();
    await userEvent.hover(canvas.getByText('$5,100/mo'));
    await expect(await within(document.body).findByRole('tooltip')).toHaveTextContent(
      '$5,100/mo · 1 card without a value',
    );
  },
};

/** Lost has no total. */
export const Lost: Story = {
  args: {
    column: {
      key: 'lost',
      name: 'Lost',
      kind: 'lost',
      count: 1,
      value_cents: 0,
    },
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('heading', { name: 'Lost 1' })).toBeVisible();
    await expect(canvas.queryByText(/\/mo$/)).toBeNull();
  },
};

/** A double-click turns the name into a field. */
export const Rename: Story = {
  args: openColumn,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.dblClick(canvas.getByRole('button', { name: 'Demo' }));
    await expect(canvas.getByRole('textbox', { name: 'Stage name' })).toHaveFocus();
    await userEvent.keyboard('{Escape}');
    await expect(canvas.getByRole('button', { name: 'Demo' })).toBeVisible();
  },
};
