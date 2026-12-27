import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { mockThreads } from '@/mocks/threads';
import { mockThread, withThreadsWorld } from './story-world';

/* The Sessions screen over the mock Threads world (fictional data): the list row states and the
 * header for each status. Light and dark run through the same stories, with axe. */

const meta = {
  title: 'Threads/Sessions',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);

const header = async (title: RegExp) => {
  const heading = await body().findByRole('heading', { level: 2, name: title });
  return within(heading.closest('header') as HTMLElement);
};

/** TH-1: running, with the lifecycle menu of the owner; the list shows every row state. */
export const Running: Story = {
  decorators: [withThreadsWorld('/threads/TH-1')],
  play: async () => {
    const head = await header(/Quality Check/);
    await expect(head.getByText('Working')).toBeVisible();
    await expect(await body().findByRole('link', { name: /Release notes/ })).toBeVisible();
  },
};

/** TH-2: a Codex thread whose turn finished: Idle (threads-composer D3). */
export const Idle: Story = {
  decorators: [withThreadsWorld('/threads/TH-2')],
  play: async () => {
    await expect((await header(/Interim read/)).getByText('Idle')).toBeVisible();
  },
};

/** TH-6: a pending approval, so the thread waits for the person (threads-composer D3). */
export const Waiting: Story = {
  decorators: [withThreadsWorld('/threads/TH-6')],
  play: async () => {
    await expect((await header(/Fix the broken links/)).getByText('Waiting for you')).toBeVisible();
  },
};

/** TH-8: the machine is starting. */
export const Provisioning: Story = {
  decorators: [withThreadsWorld('/threads/TH-8')],
  play: async () => {
    await expect((await header(/Add a retry/)).getByText('Starting')).toBeVisible();
  },
};

/** TH-3: finished; the list marks it and the header has no lifecycle menu. */
export const Done: Story = {
  decorators: [withThreadsWorld('/threads/TH-3')],
  play: async () => {
    await expect((await header(/Webinar/)).getByText('Done')).toBeVisible();
  },
};

/** TH-7: failed, so the menu offers Retry. */
export const Failed: Story = {
  decorators: [withThreadsWorld('/threads/TH-7')],
  play: async () => {
    await expect((await header(/CRM enrichment/)).getByText('Failed')).toBeVisible();
    await expect(await body().findByRole('button', { name: 'Thread actions' })).toBeVisible();
  },
};

/** TH-10: suspended. */
export const Suspended: Story = {
  decorators: [withThreadsWorld('/threads/TH-10')],
  play: async () => {
    await expect((await header(/Release notes/)).getByText('Suspended')).toBeVisible();
  },
};

/** TH-9: queued behind the pool. */
export const Queued: Story = {
  decorators: [withThreadsWorld('/threads/TH-9')],
  play: async () => {
    await expect((await header(/Summarise/)).getByText('Queued')).toBeVisible();
  },
};

/** A handover waits for the viewer's answer. */
export const HandoverRequested: Story = {
  decorators: [
    withThreadsWorld('/threads/TH-1', {
      user: 1,
      setup: () => {
        mockThread('TH-1').handover = {
          id: '0192f3a0-0000-7000-8000-00000000d401',
          from_user: mockThread('TH-1').owner_id,
          to_user: '0192f3a0-0000-7000-8000-000000000002',
          phase: 'requested',
          requested_at: '2026-10-25T13:00:00.000Z',
        };
      },
    }),
  ],
  play: async () => {
    await expect(await body().findByRole('button', { name: 'Accept' })).toBeVisible();
  },
};

/** No threads at all: the new-thread composer, docked at the bottom. */
export const Empty: Story = {
  decorators: [
    withThreadsWorld('/threads', {
      setup: () => {
        mockThreads.threads.clear();
      },
    }),
  ],
  play: async () => {
    await expect(
      await body().findByRole('textbox', { name: 'Message for a new thread' }),
    ).toBeVisible();
  },
};
