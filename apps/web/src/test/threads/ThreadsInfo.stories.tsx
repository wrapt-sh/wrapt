import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { mockThread, withThreadsWorld } from './story-world';

/* The Info panel, the ⋯ menu and the queue line over the mock Threads world (fictional data;
 * threads-ux-v2 D12, D16.2). Light and dark run through the same stories, with axe. */

const meta = {
  title: 'Threads/Info panel',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);
const info = async () =>
  within(await body().findByRole('complementary', { name: 'Thread info' }, { timeout: 10_000 }));

/** Closed by default: the conversation uses the whole width. */
export const Closed: Story = {
  decorators: [withThreadsWorld('/threads/TH-1')],
  play: async () => {
    await expect(await body().findByRole('region', { name: 'Conversation' })).toBeVisible();
    await expect(body().queryByRole('complementary', { name: 'Thread info' })).toBeNull();
  },
};

/** `?info=1` opens it: a project with its repos, the machine without an account, usage. */
export const OpenWithProject: Story = {
  decorators: [
    withThreadsWorld('/threads/TH-1?info=1', {
      setup: () => {
        mockThread('TH-1').project = {
          id: '0192f3a0-0000-7000-8000-00000000e001',
          name: 'Acme app',
          slug: 'acme-app',
        };
      },
    }),
  ],
  play: async () => {
    const panel = await info();
    await expect(await panel.findByText('Acme app')).toBeVisible();
    await expect(panel.queryByText('Account')).toBeNull();
    await expect(panel.queryByRole('switch')).toBeNull();
  },
};

/** A thread without a project says so. */
export const OpenWithoutProject: Story = {
  decorators: [
    withThreadsWorld('/threads/TH-2?info=1', {
      setup: () => {
        const thread = mockThread('TH-2');
        thread.project = null;
        thread.repos = [];
      },
    }),
  ],
  play: async () => {
    await expect(await (await info()).findByText('No project')).toBeVisible();
  },
};

/** A queued thread says why, and an administrator can follow the link to the pool. */
export const QueuedWithReason: Story = {
  decorators: [
    withThreadsWorld('/threads/TH-9', {
      setup: () => {
        mockThread('TH-9').agent = 'claude';
        mockThread('TH-9').queue_reason = 'pooled_acceptance_required';
      },
    }),
  ],
  play: async () => {
    await expect(
      await body().findByText(
        'Only shared Claude Code accounts are set up, and no admin has accepted shared logins yet.',
      ),
    ).toBeVisible();
    await expect(body().getByRole('link', { name: 'Review the account pool' })).toBeVisible();
  },
};
