import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, within } from 'storybook/test';
import { mockCatalog, mockConnections } from '@/mocks/integrations';
import { createStoryApi, withQueries } from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import type { CatalogEntry, Connection } from './api';
import { ConnectionsList } from './ConnectionsList';
import { catalogQuery, connectionsQuery } from './queries';

const meta = {
  title: 'Shell/Admin/Integrations',
  component: ConnectionsList,
  parameters: { layout: 'padded' },
  args: { scope: 'org' },
} satisfies Meta<typeof ConnectionsList>;
export default meta;

type Story = StoryObj<typeof meta>;

const services = createFixtureServices({ role: 'admin', api: createStoryApi({}) });
const seeded = (catalog: CatalogEntry[], connections: Connection[]) =>
  withQueries(services, (client) => {
    client.setQueryData(catalogQuery(services.api).queryKey, catalog);
    client.setQueryData(connectionsQuery(services.api).queryKey, connections);
  });
const shell = withShell({ services, url: '/admin/integrations' });

/** GitHub active with streams and the environment tag, Granola needing reconnect, Acme not connected. */
export const Cards: Story = {
  decorators: [seeded(mockCatalog(), mockConnections()), shell],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText('Configured by environment')).toBeVisible();
    await expect(view.getByText('Needs reconnect')).toBeVisible();
    await expect(view.getByText('Not connected')).toBeVisible();
    await expect(view.getByText('Pull requests')).toBeVisible();
  },
};

/** The provider's key was refused: the note, the primary Reconnect, the failed stream. */
export const NeedsReconnect: Story = {
  decorators: [seeded(mockCatalog(), mockConnections().slice(1)), shell],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText('The provider rejected the credentials')).toBeVisible();
    await expect(view.getByRole('button', { name: 'Reconnect' })).toBeVisible();
  },
};

/** Nothing connected yet: every card has a primary Connect. */
export const NotConnected: Story = {
  decorators: [seeded(mockCatalog(), []), shell],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect((await view.findAllByText('Not connected')).length).toBe(3);
    await expect(view.getAllByRole('button', { name: 'Connect' })).toHaveLength(3);
  },
};

/** The server holds no GitHub App: Not configured and a disabled Connect. */
export const NotConfigured: Story = {
  decorators: [
    seeded(
      mockCatalog().map((e) => (e.id === 'github' ? { ...e, configured: false } : e)),
      [],
    ),
    shell,
  ],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText('Not configured')).toBeVisible();
    await expect(view.getAllByRole('button', { name: 'Connect' })[0]).toBeDisabled();
  },
};

/** Reconnect of Granola: the current settings, a write-only key. */
export const ReconnectDialog: Story = {
  decorators: [seeded(mockCatalog(), mockConnections()), shell],
  play: async ({ canvasElement }) => {
    const granola = within(await within(canvasElement).findByRole('region', { name: /^Granola/ }));
    await userEvent.click(granola.getByRole('button', { name: 'Reconnect' }));
    const dialog = await screen.findByRole('dialog', { name: 'Reconnect Granola' });
    await expect(within(dialog).getByLabelText(/^Folder id/)).toHaveValue('fol_8Kd2mQ4xZ7pL1v');
    await expect(within(dialog).getByText('Write-only')).toBeVisible();
  },
};

/** Connect Acme: required and optional settings, a required secret. */
export const ConnectDialog: Story = {
  decorators: [seeded(mockCatalog(), mockConnections()), shell],
  play: async ({ canvasElement }) => {
    const acme = within(await within(canvasElement).findByRole('region', { name: /^Acme/ }));
    await userEvent.click(acme.getByRole('button', { name: 'Connect' }));
    const dialog = await screen.findByRole('dialog', { name: 'Connect Acme' });
    await userEvent.click(within(dialog).getByRole('button', { name: 'Connect' }));
    await expect(await within(dialog).findByText('Base URL is required.')).toBeVisible();
  },
};

/** Disconnect of an environment-declared connection shows the one-line warning. */
export const DisconnectDialog: Story = {
  decorators: [seeded(mockCatalog(), mockConnections()), shell],
  play: async ({ canvasElement }) => {
    const github = within(await within(canvasElement).findByRole('region', { name: /^GitHub/ }));
    await userEvent.click(github.getByRole('button', { name: 'Disconnect' }));
    const dialog = await screen.findByRole('dialog', { name: 'Disconnect GitHub?' });
    await expect(within(dialog).getByText(/Configured by environment/)).toBeVisible();
  },
};
