import type { Meta, StoryObj } from '@storybook/react-vite';
import type { ReactElement } from 'react';
import { expect, fn, within } from 'storybook/test';
import { createMaintenanceStore } from './maintenance-store';
import { SystemBanners } from './SystemBanners';
import { createStatusStore, type ConnectionInput, type EnvironmentInfo } from './status-store';
import { createVersionStore } from './version-store';

const meta = {
  title: 'Shell/SystemBanners',
  component: SystemBanners,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof SystemBanners>;
export default meta;

type Story = StoryObj<typeof meta>;

interface Scenario {
  environment?: EnvironmentInfo;
  connection?: ConnectionInput;
  skew?: 'available';
  maintenance?: string;
}

/** The banners over a stand-in for the view panel, so the stack and the page below it are visible. */
function scenario({ environment, connection, skew, maintenance }: Scenario): () => ReactElement {
  return () => {
    const status = createStatusStore();
    status.getState().setEnvironment(environment);
    if (connection) status.getState().setConnection(connection);
    const version = createVersionStore('dev');
    if (skew) version.getState().chunkFailed();
    const store = createMaintenanceStore();
    if (maintenance !== undefined) {
      store.getState().setMaintenance({ read_only: true, message: maintenance });
    }
    return (
      <>
        <SystemBanners
          status={status}
          version={version}
          maintenance={store}
          onReload={fn()}
          now={() => Date.now()}
        />
        <div className="border-b border-line bg-sunken px-4 py-3 text-md text-fg">View panel</div>
      </>
    );
  };
}

export const NoEnvironmentBanner: Story = {
  render: scenario({
    environment: { name: 'development', release: 'dev', data_mode: 'sample' },
  }),
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).queryByRole('status')).toBeNull();
    await expect(within(canvasElement).queryByText(/Sample data/)).toBeNull();
  },
};

export const Reconnecting: Story = {
  render: scenario({ connection: { state: 'reconnecting', downSince: Date.now() - 10_000 } }),
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByText('Reconnecting…')).toBeVisible();
  },
};

export const NewVersion: Story = {
  render: scenario({ skew: 'available' }),
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByRole('button', { name: 'Reload' })).toBeVisible();
  },
};

export const ReadOnlyMaintenance: Story = {
  render: scenario({ maintenance: 'Database upgrade, back in about ten minutes' }),
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByText('Read-only maintenance')).toBeVisible();
  },
};

export const Everything: Story = {
  render: scenario({
    environment: { name: 'staging', release: '2026.10.23.2', data_mode: 'sample' },
    connection: { state: 'fallback', downSince: Date.now() - 60_000 },
    skew: 'available',
    maintenance: 'Database upgrade',
  }),
};
