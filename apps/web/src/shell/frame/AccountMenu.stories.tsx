import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, within } from 'storybook/test';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { resetDesktopBridge } from '@/boot/desktop';
import { AccountMenu } from './AccountMenu';

const meta = {
  title: 'Shell/AccountMenu',
  component: AccountMenu,
  parameters: { layout: 'centered' },
} satisfies Meta<typeof AccountMenu>;
export default meta;

type Story = StoryObj<typeof meta>;

/** Closed: the avatar initials with the accessible name "Account menu ML". */
export const Closed: Story = {
  decorators: [withShell({ services: createFixtureServices({ role: 'admin' }) })],
  play: async ({ canvasElement }) => {
    const trigger = within(canvasElement).getByRole('button', { name: /^Account menu/ });
    await expect(trigger.querySelector('[data-avatar]')).toHaveAttribute('data-initials', 'ML');
    await expect(trigger).toHaveAttribute('aria-expanded', 'false');
  },
};

/** Open for an admin: user name, Profile, Settings, Keyboard shortcuts, Theme, Admin, Sign out (enabled). */
export const Open: Story = {
  decorators: [withShell({ services: createFixtureServices({ role: 'admin' }) })],
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: /^Account menu/ }));
    const group = await screen.findByRole('group', { name: 'Maya Lind' });
    await expect(within(group).getByRole('menuitem', { name: 'Profile' })).toBeVisible();
    await expect(screen.getByRole('menuitem', { name: /Keyboard shortcuts/ })).toBeVisible();
    await expect(screen.getByRole('menuitemradio', { name: 'System' })).toBeChecked();
    await expect(screen.getByRole('menuitem', { name: 'Admin' })).toBeVisible();
    await expect(screen.getByRole('menuitem', { name: 'Sign out' })).not.toHaveAttribute(
      'aria-disabled',
      'true',
    );
    await expect(await screen.findByRole('menu')).toBeVisible();
  },
};

/** In the Wrapt desktop app: "Switch Wrapt…" after Keyboard shortcuts shows the app's list. */
export const OpenInDesktopApp: Story = {
  decorators: [withShell({ services: createFixtureServices({ role: 'admin' }) })],
  beforeEach: () => {
    const global = window as Window & { __TAURI__?: unknown };
    resetDesktopBridge();
    global.__TAURI__ = {
      core: {
        invoke: (command: string) =>
          Promise.resolve(
            command === 'desktop_info' ? { desktop: true, version: '0.2.0', switcher: true } : null,
          ),
      },
    };
    return () => {
      delete global.__TAURI__;
      resetDesktopBridge();
    };
  },
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: /^Account menu/ }));
    const group = await screen.findByRole('group', { name: 'Maya Lind' });
    await expect(
      await within(group).findByRole('menuitem', { name: 'Switch Wrapt…' }),
    ).toBeVisible();
  },
};

/** A member has no Admin item. */
export const OpenAsMember: Story = {
  decorators: [withShell({ services: createFixtureServices({ role: 'member' }) })],
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: /^Account menu/ }));
    await screen.findByRole('menuitem', { name: 'Settings' });
    await expect(screen.queryByRole('menuitem', { name: 'Admin' })).toBeNull();
  },
};
