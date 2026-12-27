import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { mockLoops } from '@/mocks/loops';
import { withLoopsWorld } from './story-world';

/* The Loops list and detail over the mock Loops world (fictional data): the real route tree. */

const meta = {
  title: 'Loops/List and detail',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);
const loop = (key: string) => {
  const found = mockLoops.loops.get(key);
  if (!found) throw new Error(`no fixture ${key}`);
  return found;
};

/** An active loop of the viewer: stats, instructions, facts and the run history. */
export const ActiveLoop: Story = {
  decorators: [withLoopsWorld('/loops/L-2')],
  play: async () => {
    await expect(
      await body().findByRole('heading', { level: 2, name: 'Enrich paying customers' }),
    ).toBeVisible();
    await expect(await body().findByRole('table', { name: 'Run history' })).toBeVisible();
    await expect(body().getByRole('button', { name: 'Run now' })).toBeEnabled();
  },
};

/** A loop with results waiting for review, in the first group of the list. */
export const WaitingForReview: Story = {
  decorators: [withLoopsWorld('/loops/L-1')],
  play: async () => {
    const nav = await body().findByRole('navigation', { name: 'Loops' });
    await expect(
      await within(nav).findByRole('group', { name: 'Waiting for review' }),
    ).toBeVisible();
    await expect(
      await body().findByRole('heading', { level: 2, name: 'Enrich new CRM companies' }),
    ).toBeVisible();
  },
};

/** A paused loop: the pause banner names who paused it and why; Resume is the answer. */
export const Paused: Story = {
  decorators: [withLoopsWorld('/loops/L-8')],
  play: async () => {
    await expect(await body().findByRole('note', { name: 'Pause' })).toBeVisible();
    await expect(body().getByRole('button', { name: 'Resume' })).toBeVisible();
  },
};

/** A draft whose template is unavailable: the banner says what it needs; Test and Publish wait. */
export const UnavailableDraft: Story = {
  decorators: [withLoopsWorld('/loops/L-6')],
  play: async () => {
    await expect(await body().findByRole('note', { name: 'Unavailable' })).toBeVisible();
    await waitFor(() => expect(body().getByRole('button', { name: 'Test' })).toBeDisabled());
  },
};

/** A loop of another person, read by an admin: run content shows "Visible to the owner". */
export const RestrictedRuns: Story = {
  decorators: [withLoopsWorld('/loops/L-3')],
  play: async () => {
    await expect((await body().findAllByText('Visible to the owner'))[0]).toBeVisible();
  },
};

/** A member who does not own the loop can test it and read it, nothing else. */
export const MemberView: Story = {
  decorators: [withLoopsWorld('/loops/L-2', { user: 1 })],
  play: async () => {
    await expect(await body().findByRole('button', { name: 'Test' })).toBeEnabled();
    await expect(body().queryByRole('button', { name: 'Run now' })).toBeNull();
  },
};

/** The pause question: a reason is required before the button is live. */
export const PauseDialog: Story = {
  decorators: [withLoopsWorld('/loops/L-2')],
  play: async () => {
    await userEvent.click(await body().findByRole('button', { name: 'Pause' }));
    const dialog = await body().findByRole('dialog', { name: 'Pause this loop' });
    await expect(within(dialog).getByRole('button', { name: 'Pause loop' })).toBeDisabled();
  },
};

/** Review access: what a publish would allow, read from the server. */
export const ReviewAccess: Story = {
  decorators: [
    withLoopsWorld('/loops/L-2', {
      setup: () => {
        const l = loop('L-2');
        const base = l.versions[0];
        if (!base) throw new Error('no version');
        l.versions.push({ ...structuredClone(base), version: 2, state: 'draft' });
        l.draft = 2;
      },
    }),
  ],
  play: async () => {
    const [publish] = await body().findAllByRole('button', { name: 'Publish v2' });
    if (!publish) throw new Error('no publish button');
    await userEvent.click(publish);
    const dialog = await body().findByRole('dialog', { name: 'Review access' });
    await expect(await within(dialog).findByText('Company data')).toBeVisible();
  },
};

/** No loops yet: a card per template, the unavailable one disabled with its reason. */
export const Empty: Story = {
  decorators: [
    withLoopsWorld('/loops', {
      setup: () => {
        mockLoops.loops.clear();
      },
    }),
  ],
  play: async () => {
    await expect(await body().findByText('No loops yet')).toBeVisible();
    await expect(
      await body().findByRole('button', { name: /Triage production errors/ }),
    ).toBeDisabled();
  },
};
