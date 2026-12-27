import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { mockThread, withThreadsWorld } from './story-world';

/* The chat rows and the composer states over the mock Threads world (fictional data). */

const meta = {
  title: 'Threads/Chat',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

const body = () => within(document.body);

/** TH-1: user and agent messages, tool and file cards, the plan, the PR card. */
export const Conversation: Story = {
  decorators: [withThreadsWorld('/threads/TH-1')],
  play: async () => {
    await expect(await body().findByText(/Renderer done and tested/)).toBeVisible();
    await expect(await body().findByRole('region', { name: 'Plan' })).toBeVisible();
    await expect(
      await body().findByRole('group', { name: 'Pull request acme-app#412' }),
    ).toBeVisible();
    await expect((await body().findAllByText('internal/gate/comment.go'))[0]).toBeVisible();
  },
};

/** A tool card opened to its output. */
export const ToolOutput: Story = {
  decorators: [withThreadsWorld('/threads/TH-1')],
  play: async () => {
    await userEvent.click(
      await body().findByText('meetings.search("quality check PR comment", company="Northwind")'),
    );
    await expect((await body().findAllByLabelText('Output'))[0]).toBeVisible();
  },
};

/** TH-6: a pending approval, a running tool and a host the owner may allow. */
export const Approval: Story = {
  decorators: [withThreadsWorld('/threads/TH-6', { user: 1 })],
  play: async () => {
    const cards = await body().findAllByRole('group', { name: 'Allow Bash?' });
    await expect(
      within(cards.at(-1) as HTMLElement).getByRole('button', { name: 'Allow once' }),
    ).toBeVisible();
  },
};

/** The same request, seen by a viewer. */
export const ApprovalViewer: Story = {
  decorators: [withThreadsWorld('/threads/TH-6', { user: 3 })],
  play: async () => {
    await expect(await body().findByText(/Waiting for the owner or a collaborator/)).toBeVisible();
  },
};

/** TH-7: the repo access error with Retry. */
export const ErrorCard: Story = {
  decorators: [withThreadsWorld('/threads/TH-7')],
  play: async () => {
    await expect(await body().findByRole('button', { name: 'Retry' })).toBeVisible();
  },
};

/** TH-8: the machine's steps, opened from the collapsed provisioning line. */
export const Steps: Story = {
  decorators: [withThreadsWorld('/threads/TH-8')],
  play: async () => {
    await userEvent.click(await body().findByRole('button', { name: /Provisioning thread/ }));
    await expect(await body().findByRole('list', { name: 'Starting the machine' })).toBeVisible();
  },
};

/** TH-9: waiting in the queue. */
export const Queued: Story = {
  decorators: [withThreadsWorld('/threads/TH-9')],
  play: async () => {
    await expect(await body().findByText(/Queued: position/)).toBeVisible();
  },
};

/** The composer on a running thread: Stop while the box is empty, then Send now beside Send. */
export const ComposerRunning: Story = {
  decorators: [withThreadsWorld('/threads/TH-1')],
  play: async () => {
    await expect(await body().findByRole('button', { name: 'Stop' })).toBeVisible();
    await userEvent.type(await body().findByLabelText('Message Claude Code'), 'Also cap at 10.');
    await expect(await body().findByRole('button', { name: 'Send now' })).toBeVisible();
    await expect(body().getByRole('button', { name: 'Send' })).toBeEnabled();
  },
};

/** The composer on a suspended thread. */
export const ComposerSuspended: Story = {
  decorators: [withThreadsWorld('/threads/TH-10', { user: 1 })],
  play: async () => {
    await expect(await body().findByText('Suspended. Sending a message resumes it.')).toBeVisible();
  },
};

/** The composer on a finished thread. */
export const ComposerFinished: Story = {
  decorators: [withThreadsWorld('/threads/TH-3')],
  play: async () => {
    await expect(await body().findByText(/The VM was released/)).toBeVisible();
  },
};

/** The composer for a viewer. */
export const ComposerViewer: Story = {
  decorators: [withThreadsWorld('/threads/TH-6', { user: 3 })],
  play: async () => {
    await expect(await body().findByText(/You are a viewer of this thread/)).toBeVisible();
  },
};

/**
 * The composer while the console has the agent, for a collaborator: the owner opens on the
 * console, where the agent is (OS5c-3 D1).
 */
export const ComposerConsole: Story = {
  decorators: [
    withThreadsWorld('/threads/TH-1', {
      user: 1,
      setup: () => {
        mockThread('TH-1').driver = 'console';
      },
    }),
  ],
  play: async () => {
    await expect(await body().findByText(/Console has the agent; your message/)).toBeVisible();
  },
};
