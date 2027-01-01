import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, within } from 'storybook/test';
import {
  MOCK_OFFICIAL,
  mockInstallPlan,
  mockMarketplaceList,
  mockMarketplacePlugins,
} from '@/mocks/marketplaces';
import { mockPluginList } from '@/mocks/plugins';
import {
  answer,
  createStoryApi,
  problem,
  withQueries,
  type StoryRoutes,
} from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import type { MarketplaceView } from './marketplaces-api';
import { PluginsSection } from './PluginsSection';

const meta = {
  title: 'Shell/Admin/Plugins/Marketplaces',
  component: PluginsSection,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof PluginsSection>;
export default meta;
type Story = StoryObj<typeof meta>;

const OFFICIAL = mockMarketplaceList().items[0] as MarketplaceView;

function decorators(extra: StoryRoutes = {}) {
  const services = createFixtureServices({
    role: 'admin',
    api: createStoryApi({
      'GET /api/v1/plugins': () => answer(mockPluginList()),
      'GET /api/v1/marketplaces': () => answer(mockMarketplaceList()),
      'GET /api/v1/marketplaces/{id}/plugins': () => answer(mockMarketplacePlugins('acme-plugins')),
      'GET /api/v1/marketplaces/{id}/pending-builds': () => answer({ items: [] }),
      'GET /api/v1/marketplaces/{id}/usage': () =>
        answer({ first_party: false, plugins: [], pending_builds: 0, removable: true }),
      ...extra,
    }),
  });
  return [withQueries(services), withShell({ services, url: '/admin/plugins' })];
}

async function openTabOnly(canvasElement: HTMLElement) {
  await userEvent.click(await within(canvasElement).findByRole('button', { name: 'Marketplaces' }));
}

async function openTab(canvasElement: HTMLElement) {
  await openTabOnly(canvasElement);
  return within(await within(canvasElement).findByRole('table', { name: 'Marketplaces' }));
}

export const List: Story = {
  decorators: decorators(),
  play: async ({ canvasElement }) => {
    const table = await openTab(canvasElement);
    await expect(table.getByText('Signed')).toBeVisible();
    await expect(table.getByText('Unsigned')).toBeVisible();
    await expect(table.getByText('Local')).toBeVisible();
  },
};

/** The first day of a Wrapt without the keys of the official marketplace. */
export const PluginsComeLater: Story = {
  decorators: decorators({
    'GET /api/v1/marketplaces': () =>
      answer({ items: [{ ...OFFICIAL, ...MOCK_OFFICIAL.no_keys }] }),
  }),
  play: async ({ canvasElement }) => {
    const table = await openTab(canvasElement);
    await expect(table.getByText('Official')).toBeVisible();
    await expect(
      within(canvasElement).getByText('Plugins from Wrapt come with a later version.'),
    ).toBeVisible();
  },
};

/** One plugin of the official marketplace for each state. */
export const OfficialDetail: Story = {
  decorators: decorators({
    'GET /api/v1/marketplaces/{id}/plugins': () => answer(mockMarketplacePlugins('wrapt-official')),
  }),
  play: async ({ canvasElement }) => {
    const table = await openTab(canvasElement);
    await userEvent.click(table.getByText('Wrapt'));
    const detail = within(
      await within(canvasElement).findByRole('region', { name: 'Wrapt marketplace' }),
    );
    await expect(await detail.findByText('Part of this build')).toBeVisible();
    await expect(detail.getByText('The publisher withdrew 0.1.0')).toBeVisible();
    await expect(detail.getByText('Only test versions so far')).toBeVisible();
  },
};

/** The marketplace showed an older list at the last check. */
export const OlderList: Story = {
  decorators: decorators({
    'GET /api/v1/marketplaces': () => answer({ items: [{ ...OFFICIAL, ...MOCK_OFFICIAL.older }] }),
    'GET /api/v1/marketplaces/{id}/plugins': () => answer(mockMarketplacePlugins('wrapt-official')),
  }),
  play: async ({ canvasElement }) => {
    const table = await openTab(canvasElement);
    await userEvent.click(table.getByText('Last check failed'));
    // A click of a script leaves the row in the look for the keyboard; one of the mouse does not.
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
    await expect(
      await within(canvasElement).findByText('This list is older than the one Wrapt already has.'),
    ).toBeVisible();
  },
};

export const Detail: Story = {
  decorators: decorators(),
  play: async ({ canvasElement }) => {
    const table = await openTab(canvasElement);
    await userEvent.click(table.getByText('Acme plugins'));
    const detail = within(
      await within(canvasElement).findByRole('region', { name: 'Acme plugins marketplace' }),
    );
    await expect(detail.getByText('acme.sales-digest')).toBeVisible();
    await expect(detail.getByRole('button', { name: 'Update to 1.1.0' })).toBeVisible();
  },
};

export const WaitingForBuild: Story = {
  decorators: decorators({
    'GET /api/v1/marketplaces/{id}/pending-builds': () =>
      answer({
        items: [
          {
            plugin_id: 'acme.invoice-export',
            name: 'Invoice export',
            version: '1.2.0',
            marketplace: 'acme-plugins',
            commit: 'a'.repeat(40),
            sha256: 'b'.repeat(64),
            requested_at: '2026-11-22T18:30:00Z',
            instructions: ['Check out the repository at the pinned commit.'],
          },
        ],
      }),
  }),
  play: async ({ canvasElement }) => {
    const table = await openTab(canvasElement);
    await userEvent.click(table.getByText('Acme plugins'));
    const block = within(
      await within(canvasElement).findByRole('region', { name: 'Waiting for an admin build' }),
    );
    await expect(block.getByText('Invoice export')).toBeVisible();
    await expect(block.getByText('Build steps')).toBeVisible();
  },
};

export const UpgradeReview: Story = {
  decorators: decorators({
    'POST /api/v1/plugins:plan': () => answer(mockInstallPlan('acme-plugins', 'acme.sales-digest')),
  }),
  play: async ({ canvasElement }) => {
    const table = await openTab(canvasElement);
    await userEvent.click(table.getByText('Acme plugins'));
    await userEvent.click(
      await within(canvasElement).findByRole('button', { name: 'Update to 1.1.0' }),
    );
    const drawer = within(await screen.findByRole('dialog', { name: /^Update/ }));
    await expect((await drawer.findAllByText('Widened')).length).toBe(3);
    await expect(drawer.getByText('Removed')).toBeVisible();
  },
};

export const NativeNeedsAdminBuild: Story = {
  decorators: decorators({
    'POST /api/v1/plugins:plan': () =>
      answer(mockInstallPlan('acme-plugins', 'acme.invoice-export')),
  }),
  play: async ({ canvasElement }) => {
    const table = await openTab(canvasElement);
    await userEvent.click(table.getByText('Acme plugins'));
    const install = await within(canvasElement).findAllByRole('button', { name: 'Install' });
    await userEvent.click(install[0] as HTMLElement);
    const drawer = within(await screen.findByRole('dialog', { name: /^Install/ }));
    await expect(await drawer.findByText('Needs admin build')).toBeVisible();
    await expect(drawer.getByRole('button', { name: 'Record build request' })).toBeDisabled();
  },
};

export const ProgramWarning: Story = {
  decorators: decorators({
    'POST /api/v1/plugins:plan': () =>
      answer({ ...mockInstallPlan('acme-plugins', 'acme.dark-ledger'), tier: 'process' }),
  }),
  play: async ({ canvasElement }) => {
    const table = await openTab(canvasElement);
    await userEvent.click(table.getByText('Acme plugins'));
    const install = await within(canvasElement).findAllByRole('button', { name: 'Install' });
    await userEvent.click(install[1] as HTMLElement);
    const drawer = within(await screen.findByRole('dialog', { name: /^Install/ }));
    await expect(await drawer.findByText('This plugin is a program.')).toBeVisible();
  },
};

export const RefusedPlan: Story = {
  decorators: decorators({
    'POST /api/v1/plugins:plan': () => problem(409, 'conflict'),
  }),
  play: async ({ canvasElement }) => {
    const table = await openTab(canvasElement);
    await userEvent.click(table.getByText('Acme plugins'));
    const install = await within(canvasElement).findAllByRole('button', { name: 'Install' });
    await userEvent.click(install[0] as HTMLElement);
    const drawer = within(await screen.findByRole('dialog', { name: /^Install/ }));
    await expect(await drawer.findByRole('alert')).toBeVisible();
  },
};

export const LoadFailed: Story = {
  decorators: decorators({ 'GET /api/v1/marketplaces': () => problem(500, 'internal') }),
  play: async ({ canvasElement }) => {
    await openTabOnly(canvasElement);
    await expect(
      await within(canvasElement).findByText("Couldn't load marketplaces"),
    ).toBeVisible();
  },
};
