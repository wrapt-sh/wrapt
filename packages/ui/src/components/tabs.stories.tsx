import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { hasFocusOutline } from '../test/story-utils';
import { Tabs, TabsList, TabsPanel, TabsTab } from './tabs';

const meta = { title: 'Components/Tabs', component: Tabs } satisfies Meta<typeof Tabs>;
export default meta;
type Story = StoryObj<typeof meta>;

function Demo({ counts = true, disabledTab = false }: { counts?: boolean; disabledTab?: boolean }) {
  return (
    <Tabs defaultValue="overview" className="w-96">
      <TabsList aria-label="Task sections">
        <TabsTab value="overview">Overview</TabsTab>
        <TabsTab value="comments" count={counts ? 12 : undefined}>
          Comments
        </TabsTab>
        <TabsTab value="activity" count={counts ? 3 : undefined}>
          Activity
        </TabsTab>
        <TabsTab value="archive" disabled={disabledTab}>
          Archive
        </TabsTab>
      </TabsList>
      <TabsPanel value="overview" className="py-3 text-base">
        Overview panel
      </TabsPanel>
      <TabsPanel value="comments" className="py-3 text-base">
        Comments panel
      </TabsPanel>
      <TabsPanel value="activity" className="py-3 text-base">
        Activity panel
      </TabsPanel>
      <TabsPanel value="archive" className="py-3 text-base">
        Archive panel
      </TabsPanel>
    </Tabs>
  );
}

export const Default: Story = {
  render: () => <Demo />,
  /** Arrow keys move the selection, and the selected panel is the one shown. */
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const overview = canvas.getByRole('tab', { name: 'Overview' });
    await userEvent.click(overview);
    await expect(overview).toHaveAttribute('aria-selected', 'true');
    await expect(canvas.getByText('Overview panel')).toBeVisible();
    await userEvent.keyboard('{ArrowRight}');
    const comments = canvas.getByRole('tab', { name: /Comments/ });
    await expect(comments).toHaveAttribute('aria-selected', 'true');
    await expect(comments).toHaveFocus();
    await expect(canvas.getByText('Comments panel')).toBeVisible();
    await waitFor(() => expect(canvas.queryByText('Overview panel')).toBeNull());
    await userEvent.keyboard('{ArrowLeft}');
    await expect(overview).toHaveAttribute('aria-selected', 'true');
  },
};

/** A hovered, unselected tab with a count: the count is `--fg-2`, so axe color-contrast passes on `--hover`. */
export const HoveredWithCount: Story = {
  render: () => <Demo />,
  play: async ({ canvasElement }) => {
    const tab = within(canvasElement).getByRole('tab', { name: /Activity/ });
    await userEvent.hover(tab);
    await expect(tab).toHaveAttribute('aria-selected', 'false');
    await expect(tab.querySelector('[data-slot="tabs-count"]')).not.toBeNull();
  },
};

export const States: Story = {
  render: () => (
    <div className="flex flex-col gap-6 bg-bg p-3">
      <Demo disabledTab />
      <Demo counts={false} />
    </div>
  ),
  play: async ({ canvasElement }) => {
    const tabs = within(canvasElement).getAllByRole('tab', { name: 'Overview' });
    await expect(tabs).toHaveLength(2);
    await userEvent.tab();
    await expect(tabs[0]).toHaveFocus();
    await expect(within(canvasElement).getAllByRole('tab', { name: 'Archive' })[0]).toHaveAttribute(
      'data-disabled',
    );
  },
};

/** The focused tab and the focusable panel show a visible outline. */
export const KeyboardFocus: Story = {
  render: () => <Demo />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.tab();
    const tab = canvas.getByRole('tab', { name: 'Overview' });
    await expect(tab).toHaveFocus();
    await expect(hasFocusOutline(tab)).toBe(true);
    await userEvent.tab();
    const panel = canvas.getByRole('tabpanel');
    await expect(panel).toHaveFocus();
    await expect(hasFocusOutline(panel)).toBe(true);
  },
};

const MANY = [
  'Overview',
  'Comments',
  'Activity',
  'Subtasks',
  'Linked notes',
  'Meetings',
  'Experiments',
  'History',
];

/**
 * A 390 px wide container (the story narrows a div, not the viewport, so it does not exercise the
 * media query; tabs.browser.test.tsx does that at real viewport widths): the strip scrolls
 * horizontally (PRD-00 6.3) and neither wraps nor widens the page.
 */
export const Phone390: Story = {
  parameters: { layout: 'fullscreen' },
  render: () => (
    <div className="w-97.5 overflow-hidden bg-bg p-3">
      <Tabs defaultValue="overview">
        <TabsList aria-label="Task sections">
          {MANY.map((name) => (
            <TabsTab key={name} value={name.toLowerCase()}>
              {name}
            </TabsTab>
          ))}
        </TabsList>
      </Tabs>
    </div>
  ),
  play: async ({ canvasElement }) => {
    const list = within(canvasElement).getByRole('tablist');
    await expect(list.scrollWidth).toBeGreaterThan(list.clientWidth);
    await expect(getComputedStyle(list).overflowX).toBe('auto');
    await expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(
      document.documentElement.clientWidth,
    );
    // Tabs keep their size instead of shrinking or wrapping.
    const tabs = within(canvasElement).getAllByRole('tab');
    const heights = new Set(tabs.map((t) => Math.round(t.getBoundingClientRect().height)));
    await expect(heights.size).toBe(1);
    // The 2 px outline plus its 2 px offset must fit inside the scroll area.
    const first = tabs[0];
    if (!first) throw new Error('no tabs');
    await expect(
      first.getBoundingClientRect().top - list.getBoundingClientRect().top,
    ).toBeGreaterThanOrEqual(4);
    // Keyboard selection of the last tab scrolls it into view.
    await userEvent.tab();
    await userEvent.keyboard('{End}');
    const last = tabs[tabs.length - 1];
    if (!last) throw new Error('no tabs');
    await expect(last).toHaveFocus();
    await waitFor(async () => {
      const box = last.getBoundingClientRect();
      const frame = list.getBoundingClientRect();
      await expect(box.right).toBeLessThanOrEqual(frame.right + 1);
      await expect(box.left).toBeGreaterThanOrEqual(frame.left - 1);
    });
  },
};

/** At 600 px and wider an overflowing strip keeps its scrollbar; only phones hide it. */
export const DesktopOverflow: Story = {
  parameters: { layout: 'fullscreen' },
  render: () => (
    <div className="w-97.5 overflow-hidden bg-bg p-3">
      <Tabs defaultValue="overview">
        <TabsList aria-label="Task sections">
          {MANY.map((name) => (
            <TabsTab key={name} value={name.toLowerCase()}>
              {name}
            </TabsTab>
          ))}
        </TabsList>
      </Tabs>
    </div>
  ),
  play: async ({ canvasElement }) => {
    const list = within(canvasElement).getByRole('tablist');
    await expect(window.innerWidth).toBeGreaterThanOrEqual(600);
    await expect(list.scrollWidth).toBeGreaterThan(list.clientWidth);
    await expect(getComputedStyle(list).scrollbarWidth).not.toBe('none');
  },
};
