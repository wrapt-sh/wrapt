import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, within } from 'storybook/test';
import type { PrLinkView } from '../types';
import { PrChip } from './PrChip';

const pr = (
  number: number,
  state: PrLinkView['state'],
  extra: Partial<PrLinkView> = {},
): PrLinkView => ({
  id: `0190c000-0000-7000-8000-${String(number).padStart(12, '0')}`,
  repo: 'acme/app',
  number,
  url: `https://github.example/acme/app/pull/${String(number)}`,
  head_branch: `feature/change-${String(number)}`,
  state,
  draft: false,
  status: extra.draft && state === 'open' ? 'draft' : state,
  checks: { total: 0, failed: 0, pending: 0 },
  ...extra,
});

const chipName = (number: number, label: string) => `Pull request #${String(number)}: ${label}`;

const meta = {
  title: 'Modules/Threads/PR chip',
  component: PrChip,
  parameters: { layout: 'fullscreen' },
  args: { repos: [{ repo: 'acme/app', base_branch: 'main' }], pullRequests: [] },
  decorators: [
    (Story) => (
      <div className="flex min-h-80 justify-end bg-bg p-6 text-fg">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof PrChip>;
export default meta;
type Story = StoryObj<typeof meta>;

export const Draft: Story = {
  args: { pullRequests: [pr(412, 'open', { draft: true })] },
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).getByRole('button', { name: chipName(412, 'Draft') }),
    ).toBeVisible();
  },
};

export const Open: Story = {
  args: { pullRequests: [pr(412, 'open')] },
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).getByRole('button', { name: chipName(412, 'Open') }),
    ).toBeVisible();
  },
};

export const Failed: Story = {
  args: {
    pullRequests: [
      pr(431, 'open', { status: 'checks_failed', checks: { total: 9, failed: 2, pending: 0 } }),
    ],
  },
  play: async ({ canvasElement }) => {
    await userEvent.click(
      within(canvasElement).getByRole('button', { name: chipName(431, 'Checks failed') }),
    );
    const dialog = await screen.findByRole('dialog', { name: 'Pull request #431' }); // color-check-ignore: a pull request number, not a colour
    await expect(within(dialog).getByText('2 of 9 checks failed')).toBeInTheDocument();
  },
};

export const Ready: Story = {
  args: {
    pullRequests: [
      pr(433, 'open', { status: 'ready', checks: { total: 9, failed: 0, pending: 0 } }),
    ],
  },
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).getByRole('button', {
        name: `${chipName(433, 'Ready to merge')} · Checks passed`,
      }),
    ).toBeVisible();
  },
};

export const Pending: Story = {
  args: {
    pullRequests: [
      pr(427, 'open', { status: 'checks_pending', checks: { total: 9, failed: 0, pending: 3 } }),
    ],
  },
  play: async ({ canvasElement }) => {
    await userEvent.click(
      within(canvasElement).getByRole('button', { name: chipName(427, 'Checks running') }),
    );
    const dialog = await screen.findByRole('dialog', { name: 'Pull request #427' }); // color-check-ignore: a pull request number, not a colour
    await expect(within(dialog).getByText('3 of 9 checks running')).toBeInTheDocument();
  },
};

export const Merged: Story = {
  args: { pullRequests: [pr(409, 'merged')] },
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).getByRole('button', { name: chipName(409, 'Merged') }),
    ).toBeVisible();
  },
};

export const Closed: Story = {
  args: { pullRequests: [pr(398, 'closed')] },
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).getByRole('button', { name: chipName(398, 'Closed') }),
    ).toBeVisible();
  },
};

export const Several: Story = {
  args: {
    pullRequests: [pr(398, 'closed'), pr(409, 'merged'), pr(412, 'open', { draft: true })],
  },
  play: async ({ canvasElement }) => {
    await userEvent.click(
      within(canvasElement).getByRole('button', { name: chipName(412, 'Draft') }),
    );
    const dialog = await screen.findByRole('dialog', { name: 'Pull requests' });
    await expect(within(dialog).getAllByRole('link', { name: 'Open on GitHub' })).toHaveLength(3);
  },
};
