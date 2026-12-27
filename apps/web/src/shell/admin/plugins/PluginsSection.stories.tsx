import type { FetchResultLike } from '@wrapt/api-client/query';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, within } from 'storybook/test';
import { mockPluginList } from '@/mocks/plugins';
import { answer, createStoryApi, problem, withQueries } from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { PluginsSection } from './PluginsSection';

const meta = {
  title: 'Shell/Admin/Plugins',
  component: PluginsSection,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof PluginsSection>;
export default meta;
type Story = StoryObj<typeof meta>;

function decorators(list: () => FetchResultLike) {
  const services = createFixtureServices({
    role: 'admin',
    api: createStoryApi({ 'GET /api/v1/plugins': list }),
  });
  return [withQueries(services), withShell({ services, url: '/admin/plugins' })];
}

export const List: Story = {
  decorators: decorators(() => answer(mockPluginList())),
  play: async ({ canvasElement }) => {
    const table = within(await within(canvasElement).findByRole('table', { name: 'Plugins' }));
    await expect(table.getByText('Ledger')).toBeVisible();
    await expect(table.getAllByText('Core')).toHaveLength(3);
  },
};

export const Drawer: Story = {
  // No first-party manifest `requires` a removable plugin, so Analytics gets a fixture dependent.
  decorators: decorators(() => {
    const list = mockPluginList();
    return answer({
      items: [
        ...list.items,
        {
          ...list.items[0],
          id: 'fixture-dependent',
          name: 'Fixture dependent',
          core: false,
          requires: ['analytics'],
        },
      ],
    });
  }),
  play: async ({ canvasElement }) => {
    const table = within(await within(canvasElement).findByRole('table', { name: 'Plugins' }));
    await userEvent.click(table.getByText('analytics'));
    const drawer = within(await screen.findByRole('dialog', { name: 'Analytics' }));
    await expect(drawer.getByRole('button', { name: 'Disable' })).toBeDisabled();
  },
};

export const Empty: Story = {
  decorators: decorators(() => answer({ items: [] })),
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText('No plugins installed')).toBeVisible();
  },
};

export const LoadFailed: Story = {
  decorators: decorators(() => problem(500, 'internal')),
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText("Couldn't load plugins")).toBeVisible();
  },
};
