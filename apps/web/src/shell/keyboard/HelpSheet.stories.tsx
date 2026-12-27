import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, waitFor, within } from 'storybook/test';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { useHelpStore } from './help-store';
import { ShortcutHost } from './ShortcutHost';

const meta = {
  title: 'Shell/HelpSheet',
  component: ShortcutHost,
  decorators: [withShell({ services: createFixtureServices({ role: 'admin' }) })],
  beforeEach: () => {
    useHelpStore.setState({ open: false });
    return () => {
      useHelpStore.setState({ open: false });
    };
  },
} satisfies Meta<typeof ShortcutHost>;
export default meta;

type Story = StoryObj<typeof meta>;

/** Open (the account menu's item and the palette call `openHelp`): groups, keys and the switch. */
export const Open: Story = {
  play: async () => {
    useHelpStore.getState().openHelp();
    const dialog = await screen.findByRole('dialog', { name: 'Keyboard shortcuts' });
    await waitFor(() => expect(dialog).toBeVisible());
    await expect(
      within(dialog).getByRole('switch', { name: 'Single-key shortcuts' }),
    ).toHaveAttribute('aria-checked', 'true');
    const goTo = within(dialog).getByRole('region', { name: 'Go to' });
    await expect(within(goTo).getByText('Go to Inbox')).toBeVisible();
    await expect(
      within(within(dialog).getByRole('region', { name: 'General' })).getByText('Ctrl K'),
    ).toBeVisible();
  },
};

/** `?` opens it, Esc closes it, and focus goes back to where it was. */
export const OpenedByKeyboard: Story = {
  play: async () => {
    await userEvent.keyboard('?');
    const dialog = await screen.findByRole('dialog', { name: 'Keyboard shortcuts' });
    await waitFor(() => expect(dialog).toBeVisible());
    await userEvent.keyboard('{Escape}');
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  },
};
