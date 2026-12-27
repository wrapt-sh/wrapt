import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { mockThreads } from '@/mocks/threads';
import { withThreadsWorld } from './story-world';

/* The new-thread composer at /threads over the mock Threads world
 * (fictional data). Light and dark run through the same stories, with axe. */

const meta = {
  title: 'Threads/Dialog',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);
const composer = () => body().findByRole('textbox', { name: 'Message for a new thread' });

/** The composer with its defaults: an empty box, Send off, the project chip under it. */
export const DialogDefault: Story = {
  decorators: [withThreadsWorld('/threads')],
  play: async () => {
    await expect(await composer()).toBeVisible();
    await expect(body().getByRole('button', { name: 'Send' })).toBeDisabled();
  },
};

/** A task linked from the URL: its tag sits in the box, and Send is on. */
export const DialogWithTask: Story = {
  decorators: [withThreadsWorld('/threads?task=T-205&title=Quality%20Check')],
  play: async () => {
    await expect(await body().findByText('Quality Check')).toBeVisible();
    await expect(body().getByRole('button', { name: 'Remove task' })).toBeVisible();
    await expect(body().getByRole('button', { name: 'Send' })).toBeEnabled();
  },
};

/**
 * Nothing is free: the thread will queue, and the note above the box says why. The accounts cool
 * down; with none at all the agent could not be used (OS5b-1).
 */
export const DialogWillQueue: Story = {
  decorators: [
    withThreadsWorld('/threads', {
      setup: () => {
        for (const b of mockThreads.buckets.values())
          if (b.label.startsWith('claude')) b.status = 'cooling';
        mockThreads.queueReason = 'no_free_seat';
      },
    }),
  ],
  play: async () => {
    await expect(
      await body().findByText(
        'No Claude Code account is free right now; the thread starts when one frees up.',
      ),
    ).toBeVisible();
  },
};

/** The server refuses the start: the line says why, and the message stays. */
export const DialogError: Story = {
  decorators: [
    withThreadsWorld('/threads', {
      setup: () => {
        mockThreads.failWrites = { status: 503, times: 1, detail: 'Agents are paused for now.' };
      },
    }),
  ],
  play: async () => {
    await userEvent.type(await composer(), 'Check the links{Enter}');
    await expect(await body().findByText('Agents are paused for now.')).toBeVisible();
  },
};
