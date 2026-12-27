import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { RUNNER_LAST_SEEN, waitingOnRunner } from '@/mocks/threads-fixtures';
import { mockThreads } from '@/mocks/threads';
import { mockThread, withThreadsWorld } from './story-world';

/** "HH:MM" in the reader's time zone (the test may not import a module's code). */
const clockTime = (iso: string): string => {
  const d = new Date(iso);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
};

/* Runner choice (OV4e) over the mock Threads world (fictional data): the machine chip of the new-thread
 * composer, a default that cannot be used, the wait sentence, the thread header's runner chip, the
 * queue line, and the owner's way out of the wait, "Continue on another runner" (moved and
 * continued). One story of each layout: the words of every state are unit tests
 * (`new-composer-chips`, `chat-composer`, `ThreadHeader`). */

const meta = {
  title: 'Threads/Runner choice',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);
const seen = clockTime(RUNNER_LAST_SEEN);

/** The machine chip's popover of the new-thread composer, opened. */
const machinePop = async () => {
  await body().findByRole('textbox', { name: 'Message for a new thread' });
  const trigger = await body().findByTitle('Where the thread runs');
  await userEvent.click(trigger);
  await userEvent.unhover(trigger);
  return within(await body().findByRole('dialog', { name: 'Where the thread runs' }));
};

/** The instance default as the dialog's options carry it. */
const instanceDefault = (name: string, state: string) => () => {
  mockThreads.runnerChoice.instanceDefault = { name, state, allowed: true } as never;
};

// ---- The picker in the New thread dialog -------------------------------------------------------

/** The machine popover open: every state, the default marked, the draining runner greyed. */
export const PickerOpen: Story = {
  decorators: [withThreadsWorld('/threads')],
  play: async () => {
    const d = await machinePop();
    await expect(d.getByRole('button', { name: /edge-arm/ })).toBeDisabled();
    await waitFor(() =>
      expect(
        within(d.getByRole('button', { name: /lab-docker/ })).getByText('Default'),
      ).toBeVisible(),
    );
  },
};

/** The default is draining: nothing is preselected and the dialog says why. */
export const DefaultDraining: Story = {
  decorators: [withThreadsWorld('/threads', { setup: instanceDefault('edge-arm', 'draining') })],
  play: async () => {
    const d = await machinePop();
    await waitFor(async () =>
      expect(await d.findByText('edge-arm is draining; pick a runner.')).toBeVisible(),
    );
  },
};

/** The default is full: the dialog says the thread will wait for a slot. */
export const ChoiceFull: Story = {
  decorators: [withThreadsWorld('/threads', { setup: instanceDefault('mac-mini', 'full') })],
  play: async () => {
    await expect(
      await body().findByText('mac-mini is full (2/2); the thread will start when a slot frees.'),
    ).toBeVisible();
  },
};

// ---- The thread header's runner chip -----------------------------------------------------------

/** TH-4 runs on a connected runner: the chip's dot, and the popover line when it is opened. */
export const ChipOnline: Story = {
  decorators: [
    withThreadsWorld('/threads/TH-4', {
      setup: () => {
        const runner = mockThread('TH-4').runner;
        if (!runner) throw new Error('fixture TH-4 runner');
        Object.assign(runner, { state: 'online', running: 2, max_running: 4 });
      },
    }),
  ],
  play: async () => {
    await userEvent.click(await body().findByTitle('Runner and its limits'));
    const line = await body().findByText('Online · 2 of 4 running');
    // The popover fades in: it is visible once the animation has run.
    await waitFor(() => expect(line).toBeVisible());
  },
};

// ---- The queue line ----------------------------------------------------------------------------

/** TH-9 is queued for a runner reason; its header shows the runner, its line says why. */
const queued = (reason: string, runner: Record<string, unknown>, sentence: string): Story => ({
  decorators: [
    withThreadsWorld('/threads/TH-9', {
      setup: () => {
        const thread = mockThread('TH-9');
        thread.queue_reason = reason as never;
        thread.queue_runner = {
          running: 0,
          max_running: null,
          last_seen: null,
          ...runner,
        } as never;
      },
    }),
  ],
  play: async () => {
    await expect(await body().findByText(sentence)).toBeVisible();
  },
});

export const QueueFull: Story = queued(
  'runner_busy',
  { name: 'mac-mini', state: 'full', running: 2, max_running: 2 },
  'mac-mini is full (2/2); the thread will start when a slot frees.',
);
export const QueueOffline: Story = queued(
  'runner_offline',
  { name: 'build-box', state: 'offline', last_seen: RUNNER_LAST_SEEN },
  `build-box is offline (last seen ${seen}); the thread will start when it reconnects.`,
);
export const QueueNeverConnected: Story = queued(
  'runner_offline',
  { name: 'spare-vm', state: 'never_seen' },
  'spare-vm has not connected yet; the thread will start when it connects.',
);

// ---- Continue on another runner (the owner of a waiting thread) --------------------------------

const TOM = 1;
const CONTINUE = 'Continue on another runner';

/** TH-9, Tom's thread, waits for the full `mac-mini`; `pinned` gives it a sandbox and a branch. */
const waiting = (pinned: boolean) => () => {
  waitingOnRunner(mockThread('TH-9'), { pinned, ...(pinned ? { branch: 'th-9/fix' } : {}) });
};

const continueDialog = async () => {
  await userEvent.click(await body().findByRole('button', { name: CONTINUE }));
  const root = await body().findByRole('dialog', { name: CONTINUE });
  await within(root).findByRole('option', { name: /lab-docker/ });
  return within(root);
};

/** The owner's queue line: the sentence and the button. */
export const QueueWithContinue: Story = {
  decorators: [withThreadsWorld('/threads/TH-9', { user: TOM, setup: waiting(false) })],
  play: async () => {
    await expect(
      await body().findByText('mac-mini is full (2/2); the thread will start when a slot frees.'),
    ).toBeVisible();
    await expect(await body().findByRole('button', { name: CONTINUE })).toBeVisible();
  },
};

/** A thread that has not started: the dialog says it will start on the runner picked. */
export const ContinueDialogMoved: Story = {
  decorators: [withThreadsWorld('/threads/TH-9', { user: TOM, setup: waiting(false) })],
  play: async () => {
    const d = await continueDialog();
    await expect(d.getByRole('note')).toHaveTextContent(
      'TH-9 has not started. It will start on the runner you pick.',
    );
    await expect(d.queryByRole('option', { name: /mac-mini/ })).toBeNull();
    await expect(d.getByRole('button', { name: 'Move thread' })).toBeVisible();
  },
};

/** A pinned thread: a new thread from the pushed branch, and "End TH-9 too". */
export const ContinueDialogContinued: Story = {
  decorators: [withThreadsWorld('/threads/TH-9', { user: TOM, setup: waiting(true) })],
  play: async () => {
    const d = await continueDialog();
    await expect(d.getByRole('note')).toHaveTextContent(
      /from branch th-9\/fix where it was pushed/,
    );
    await expect(d.getByRole('checkbox', { name: 'End TH-9 too' })).toBeVisible();
    await expect(d.getByRole('button', { name: 'Start new thread' })).toBeVisible();
  },
};

/** Someone who does not own the thread, an administrator here, sees the sentence and no button. */
export const QueueNotOwner: Story = {
  decorators: [withThreadsWorld('/threads/TH-9', { setup: waiting(false) })],
  play: async () => {
    await expect(
      await body().findByText('mac-mini is full (2/2); the thread will start when a slot frees.'),
    ).toBeVisible();
    await expect(body().queryByRole('button', { name: CONTINUE })).toBeNull();
  },
};
