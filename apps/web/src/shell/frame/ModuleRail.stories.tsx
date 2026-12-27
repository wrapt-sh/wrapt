import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { createFixtureServices } from '@/test/fixtures/services';
import { createFixtureModules } from '@/test/fixtures/modules';
import { withShell } from '@/test/with-shell';
import { ModuleRail } from './ModuleRail';

const meta = {
  title: 'Shell/ModuleRail',
  component: ModuleRail,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof ModuleRail>;
export default meta;

type Story = StoryObj<typeof meta>;

const modulesNav = (canvasElement: HTMLElement) =>
  within(canvasElement).getByRole('navigation', { name: 'Modules' });

/** Loops is a rail item after Threads and is current on /loops/*. */
export const LoopsPromoted: Story = {
  decorators: [
    withShell({ services: createFixtureServices({ role: 'admin' }), url: '/loops/L-3' }),
  ],
  play: async ({ canvasElement }) => {
    const nav = modulesNav(canvasElement);
    await expect(within(nav).getByRole('link', { name: 'Loops' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    await expect(within(nav).getByRole('link', { name: 'Threads' })).not.toHaveAttribute(
      'aria-current',
    );
    await expect(within(nav).getByRole('separator')).toBeInTheDocument();
  },
};

/** A guest does not see CRM. */
export const Guest: Story = {
  decorators: [withShell({ services: createFixtureServices({ role: 'guest' }), url: '/tasks' })],
  play: async ({ canvasElement }) => {
    const nav = modulesNav(canvasElement);
    await expect(within(nav).queryByRole('link', { name: 'CRM' })).toBeNull();
    await expect(within(nav).getByRole('link', { name: 'Tasks' })).toHaveAttribute(
      'aria-current',
      'page',
    );
  },
};

/** On macOS the search announces Meta+K. */
export const KeyShortcutOnMac: Story = {
  decorators: [
    withShell({ services: createFixtureServices({ role: 'admin', platform: 'mac' }), url: '/' }),
  ],
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByRole('button', { name: /^Search/ })).toHaveAttribute(
      'aria-keyshortcuts',
      'Meta+K',
    );
  },
};

/** Modules contribute status items (always visible in the rail) and a nav indicator. */
export const StatusItemsAndIndicator: Story = {
  decorators: [
    withShell({
      services: createFixtureServices({
        role: 'admin',
        modules: createFixtureModules().map((m) =>
          m.id === 'threads'
            ? {
                ...m,
                statusItems: [
                  {
                    id: 'pool',
                    order: 10,
                    Item: () => <a href="/threads/pool">3 of 6 accounts busy</a>,
                  },
                ],
                navIndicator: () => (
                  <span
                    role="img"
                    aria-label="Agent threads running"
                    className="size-1.5 rounded-full bg-good"
                  />
                ),
              }
            : m,
        ),
      }),
      url: '/tasks',
    }),
  ],
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).getByRole('link', { name: '3 of 6 accounts busy' }),
    ).toBeVisible();
    await expect(
      within(modulesNav(canvasElement)).getByRole('img', { name: 'Agent threads running' }),
    ).toBeInTheDocument();
  },
};
