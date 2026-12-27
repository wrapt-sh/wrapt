import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, fireEvent, userEvent, waitFor, within } from 'storybook/test';
import { QueryClientProvider } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import { createApiFromRequest, type HttpMethod, type PlatformPath } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { mockInbox } from '@/mocks/inbox';
import { MOCK_USERS } from '@/mocks/fixtures';
import { createFixtureServices } from '@/test/fixtures/services';
import { newQueryClient, ok } from '@/test/data-layer';
import { withShell } from '@/test/with-shell';
import { InboxScreen } from './InboxScreen';
import type { InboxItem } from './api';

const items: InboxItem[] = [
  ...(mockInbox.items.get(MOCK_USERS[0]?.user.id ?? '')?.values() ?? []),
].filter((item) => item.state === 'open' && !item.group_key);
const services = createFixtureServices({
  api: createApiFromRequest(<T,>(method: HttpMethod, path: PlatformPath) =>
    Promise.resolve(
      ok(
        (method === 'GET' && path === '/api/v1/inbox/items'
          ? { items, next_cursor: null }
          : { items: [], next_cursor: null }) as T,
      ),
    ),
  ),
});
function InboxStory() {
  const [state] = useState(() => {
    const queryClient = newQueryClient();
    const layer = createDataLayer(queryClient, {
      registry: services.registry,
      viewer: () => ({ role: services.user.role, features: services.features }),
    });
    setDataLayer(layer);
    return { queryClient, layer };
  });
  useEffect(
    () => () => {
      state.layer.dispose();
      state.queryClient.clear();
      setDataLayer(undefined);
    },
    [state],
  );
  return (
    <QueryClientProvider client={state.queryClient}>
      <div className="bg-bg text-fg">
        <h1 className="border-b border-line px-4 py-3 text-lg font-semibold">Inbox</h1>
        <InboxScreen />
      </div>
    </QueryClientProvider>
  );
}
const meta = {
  title: 'Shell/Inbox',
  component: InboxStory,
  decorators: [withShell({ services, url: '/inbox' })],
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof InboxStory>;
export default meta;
type Story = StoryObj<typeof meta>;
export const All: Story = {
  play: async ({ canvasElement }) => {
    await expect(
      await within(canvasElement).findByRole('grid', { name: 'Inbox items' }),
    ).toBeVisible();
  },
};

export const RowControls: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const grid = await canvas.findByRole('grid', { name: 'Inbox items' });
    const rows = within(grid).getAllByRole('row');
    const first = rows[0],
      second = rows[1];
    if (!first || !second) throw new Error('Missing Inbox story rows');
    const actions = within(first).getByRole('button', { name: /Actions for/ });
    const checkbox = within(first).getByRole('checkbox');
    const otherCheckbox = within(second).getByRole('checkbox');
    const cell = within(first).getAllByRole('gridcell')[1];
    if (!cell) throw new Error('Missing Inbox main cell');
    const selectAll = canvas.getByRole('checkbox', { name: 'Select all in view' });
    selectAll.focus();
    await userEvent.unhover(first);
    await expect(getComputedStyle(actions).opacity).toBe('0');
    await waitFor(async () => {
      await expect(getComputedStyle(checkbox).opacity).toBe('0');
    });
    await userEvent.hover(first);
    // Storybook's synthetic hover dispatches events without moving Chromium's pointer.
    await expect(actions).toHaveClass('group-hover/inbox-row:opacity-100');
    await expect(checkbox).toHaveClass('group-hover/inbox-row:opacity-100');
    await userEvent.unhover(first);
    cell.focus();
    await expect(getComputedStyle(actions).opacity).toBe('1');
    await waitFor(async () => {
      await expect(getComputedStyle(checkbox).opacity).toBe('1');
    });
    await userEvent.keyboard('{Shift>}{F10}{/Shift}');
    await waitFor(async () => {
      await expect(within(document.body).getByRole('menuitem', { name: 'Select' })).toBeVisible();
    });
    await userEvent.keyboard('{Escape}');
    await waitFor(async () => {
      await expect(within(document.body).queryByRole('menu')).toBeNull();
    });
    await fireEvent.contextMenu(cell);
    await waitFor(async () => {
      await expect(within(document.body).getByRole('menuitem', { name: 'Select' })).toBeVisible();
    });
    await userEvent.keyboard('{Escape}');
    await waitFor(async () => {
      await expect(within(document.body).queryByRole('menu')).toBeNull();
    });
    await userEvent.click(checkbox);
    selectAll.focus();
    await userEvent.unhover(first);
    await waitFor(async () => {
      await expect(getComputedStyle(otherCheckbox).opacity).toBe('1');
    });
    await userEvent.click(checkbox);
    selectAll.focus();
    await userEvent.unhover(first);
    await waitFor(async () => {
      await expect(getComputedStyle(otherCheckbox).opacity).toBe('0');
    });
  },
};
