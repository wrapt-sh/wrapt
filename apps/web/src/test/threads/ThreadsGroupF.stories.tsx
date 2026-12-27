import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockThread, withThreadsWorld } from './story-world';

/* The Console view, refs and inbox renderers over the mock Threads world (fictional data). */

const meta = {
  title: 'Threads/Console, refs and inbox',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;
const body = () => within(document.body);

/**
 * The owner where the console has the agent (OS5c-3): the terminal's tab bar with the agent's tab
 * and no driver row; the header's Chat | Console switch is the handoff.
 */
export const ConsoleOwner: Story = {
  decorators: [
    withThreadsWorld('/threads/TH-1?mode=console', {
      setup: () => {
        mockThread('TH-1').driver = 'console';
      },
    }),
  ],
  play: async () => {
    const tabs = await body().findByRole('tablist', { name: 'Console tabs' });
    await expect(within(tabs).getByRole('tab', { name: 'Claude Code' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    await expect(body().queryByText(/has the agent/)).toBeNull();
    // AG4's console, not a fallback panel; no gateway runs in Storybook, so it reports a lost connection.
    await expect(
      await body().findByRole('tabpanel', { name: 'Terminal' }, { timeout: 5000 }),
    ).toBeVisible();
    // The connect bar is gone (TC2): Connect in the header copies `wrapt thread ssh TH-1`.
    await expect(body().getByRole('button', { name: 'Connect' })).toBeVisible();
    await expect(body().queryByText('wrapt thread ssh TH-1')).toBeNull();
    await expect(body().queryByText(/browser console is not available/)).toBeNull();
  },
};

/** A viewer gets a read-only ticket: the tab bar says Read-only, and there is nothing to switch. */
export const ConsoleViewer: Story = {
  decorators: [
    withThreadsWorld('/threads/TH-1?mode=console', {
      user: 3,
      setup: () => {
        mockThread('TH-1').members.push({
          user_id: MOCK_USERS[3]?.user.id ?? '',
          role: 'viewer',
          added_at: '2026-10-25T10:00:00.000Z',
        });
      },
    }),
  ],
  play: async () => {
    await expect(await body().findByText('Read-only', undefined, { timeout: 5000 })).toBeVisible();
    await expect(body().queryByText(/has the agent/)).toBeNull();
    await expect(body().queryByRole('button', { name: 'Continue in console' })).toBeNull();
  },
};

/** A collaborator watches the console while the chat has the agent: only their view changed. */
export const ConsoleCollaborator: Story = {
  decorators: [withThreadsWorld('/threads/TH-1?mode=console', { user: 1 })],
  play: async () => {
    await expect(await body().findByRole('tablist', { name: 'Console tabs' })).toBeVisible();
    await expect(body().queryByText(/has the agent/)).toBeNull();
    await expect(body().queryByRole('button', { name: 'Back to chat' })).toBeNull();
  },
};

/** The peek of a thread ref, over the sessions list. */
export const ThreadPeek: Story = {
  decorators: [withThreadsWorld('/threads/TH-1?peek=TH-2')],
  play: async () => {
    await expect(await body().findByRole('link', { name: 'Open thread' })).toHaveAttribute(
      'href',
      '/threads/TH-2',
    );
  },
};
