import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { withShell } from '@/test/with-shell';
import { ViewBar } from './ViewBar';
import { ViewBarProvider, ViewBarSlot } from './ViewBarSlot';
import { Button, Icon } from '@wrapt/ui';
import { Plus } from 'lucide-react';

const meta = {
  title: 'Shell/ViewBar',
  component: ViewBar,
  parameters: { layout: 'fullscreen' },
  decorators: [
    withShell(),
    // In the app the view bar sits at the top of <main>.
    (Story) => (
      <ViewBarProvider>
        <main>
          <Story />
        </main>
      </ViewBarProvider>
    ),
  ],
} satisfies Meta<typeof ViewBar>;
export default meta;

type Story = StoryObj<typeof meta>;

const threadsTabs = [
  { id: 'sessions', label: 'Sessions', to: '/threads' },
  { id: 'loops', label: 'Loops', to: '/loops' },
  { id: 'pool', label: 'Account pool', to: '/threads/pool' },
];

/** Threads while Loops is a tab; the Loops tab is current. */
export const WithTabs: Story = {
  args: { title: 'Threads', icon: 'threads', tabs: threadsTabs, activeTab: threadsTabs[1] },
  play: async ({ canvasElement }) => {
    const c = within(canvasElement);
    const h1 = c.getByRole('heading', { level: 1, name: 'Threads' });
    await expect(h1).toHaveAttribute('tabindex', '-1');
    const tabs = c.getByRole('navigation', { name: 'Threads sections' });
    await expect(within(tabs).getByRole('link', { name: 'Loops' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    await expect(within(tabs).getByRole('link', { name: 'Sessions' })).not.toHaveAttribute(
      'aria-current',
    );
  },
};

const ToReview = () => <span className="text-accent-ink">5 to review</span>;
const countedTabs = threadsTabs.map((tab) =>
  tab.id === 'loops' ? { ...tab, Count: ToReview } : tab,
);

/** The Loops tab with its count ("5 to review", accent ink) after the label (AG7b D10). */
export const WithTabCount: Story = {
  args: { title: 'Threads', icon: 'threads', tabs: countedTabs, activeTab: countedTabs[1] },
  play: async ({ canvasElement }) => {
    const tabs = within(canvasElement).getByRole('navigation', { name: 'Threads sections' });
    await expect(within(tabs).getByRole('link', { name: 'Loops 5 to review' })).toHaveAttribute(
      'aria-current',
      'page',
    );
  },
};

export const WithoutTabs: Story = {
  args: { title: 'Tasks', icon: 'tasks' },
  play: async ({ canvasElement }) => {
    const c = within(canvasElement);
    await expect(c.getByRole('heading', { level: 1, name: 'Tasks' })).toBeVisible();
    await expect(c.queryByRole('navigation')).toBeNull();
  },
};

/** A shell route: title and icon from its static data, no tabs. */
export const ShellRoute: Story = {
  args: { title: 'Inbox', icon: 'inbox' },
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).getByRole('heading', { level: 1, name: 'Inbox' }),
    ).toBeVisible();
  },
};

const inboxTabs = [
  { id: 'all', label: 'All', to: '/inbox/all', count: 12 },
  {
    id: 'needs_action',
    label: 'Needs action',
    to: '/inbox/needs_action',
    count: 4,
    actionable: true,
  },
  { id: 'review', label: 'Review', to: '/inbox/review', count: 3, actionable: true },
  { id: 'done', label: 'Done', to: '/inbox/done', count: 0 },
];
export const CountedTabs: Story = {
  args: { title: 'Inbox', icon: 'inbox', tabs: inboxTabs, activeTab: inboxTabs[1] },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    for (const [name, count, color] of [
      ['All 12', '12', 'text-fg-2'],
      ['Needs action 4', '4', 'text-accent-ink'],
      ['Review 3', '3', 'text-accent-ink'],
      ['Done 0', '0', 'text-fg-2'],
    ] as const) {
      const tab = canvas.getByRole('link', { name });
      const number = within(tab).getByText(count);
      await expect(tab).toHaveAccessibleName(tab.textContent);
      await expect(number).toHaveClass('ml-1.5', 'font-mono', 'text-[11px]', color);
      await expect(getComputedStyle(number).backgroundColor).toBe('rgba(0, 0, 0, 0)'); // color-check-ignore: computed transparent
      await expect(getComputedStyle(number).padding).toBe('0px');
    }
  },
};

export const WithSlots: Story = {
  args: { title: 'Tasks', icon: 'tasks' },
  render: (args) => (
    <>
      <ViewBar {...args} />
      <ViewBarSlot placement="tabs">
        <nav aria-label="Task layout" className="flex items-center gap-1">
          <button
            type="button"
            aria-current="page"
            className="inline-flex h-6.5 items-center rounded-sm border border-line-2 bg-surface px-2.5 text-md font-medium shadow-sm"
          >
            Board
          </button>
          <button
            type="button"
            className="inline-flex h-6.5 items-center rounded-sm border border-transparent px-2.5 text-md font-medium text-fg-2 hover:bg-hover"
          >
            List
          </button>
        </nav>
      </ViewBarSlot>
      <ViewBarSlot placement="end">
        <span className="text-sm text-fg-3">21 open</span>
        <Button variant="ghost" size="sm">
          Saved views
        </Button>
        <Button variant="ghost" size="sm">
          Display
        </Button>
        <Button variant="primary">
          <Icon icon={Plus} />
          New task
        </Button>
      </ViewBarSlot>
    </>
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const heading = canvas.getByRole('heading', { name: 'Tasks', level: 1 });
    const bar = heading.parentElement;
    if (!bar) throw new Error('Missing view bar');
    await expect(heading).toHaveAttribute('data-view-heading');
    await expect(bar.getBoundingClientRect().height).toBe(44);
    await expect(within(bar).getByRole('button', { name: 'Board' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    await expect(within(bar).getByRole('button', { name: 'New task' })).toBeVisible();
  },
};
