import type { Meta, StoryObj } from '@storybook/react-vite';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import type { GitRepoStatus, ThreadGit } from '../types';
import { ChangesChip } from './ChangesChip';

const app = (extra: Partial<GitRepoStatus> = {}): GitRepoStatus => ({
  repo: 'acme/app',
  branch: 'feat/qc-pr-comment',
  ahead: 0,
  files_changed: 2,
  additions: 103,
  deletions: 9,
  files: [
    { path: 'internal/gate/comment.go', additions: 62, deletions: 9, status: 'modified' },
    { path: 'internal/gate/comment_test.go', additions: 41, deletions: 0, status: 'modified' },
  ],
  more: 0,
  ...extra,
});
const git = (...repos: GitRepoStatus[]): ThreadGit => ({
  repos,
  reported_at: '2026-12-04T10:00:00.000Z',
});

function ChipStory({ value }: { value: ThreadGit | null }) {
  const [client] = useState(
    () => new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } }),
  );
  useEffect(
    () => () => {
      client.clear();
    },
    [client],
  );
  return (
    <QueryClientProvider client={client}>
      <div className="flex min-h-80 justify-end bg-bg p-6 text-fg" data-testid="stage">
        <ChangesChip threadKey="TH-1" git={value} />
      </div>
    </QueryClientProvider>
  );
}

const meta = {
  title: 'Modules/Threads/Changes chip',
  component: ChipStory,
} satisfies Meta<typeof ChipStory>;
export default meta;
type Story = StoryObj<typeof meta>;

export const OneRepo: Story = {
  args: { value: git(app()) },
  play: async ({ canvasElement }) => {
    const chip = await within(canvasElement).findByRole('button', { name: /2 files/ });
    await userEvent.click(chip);
    const pop = within(
      await within(document.body).findByRole('dialog', { name: 'Uncommitted changes' }),
    );
    // The popup fades in, so it is visible only once its opening transition ends.
    await waitFor(() => expect(pop.getByText('internal/gate/comment.go')).toBeVisible());
  },
};

export const SeveralReposWithMore: Story = {
  args: {
    value: git(app({ files_changed: 52, more: 50 }), {
      repo: 'acme/site',
      branch: 'feat/qc-pr-comment',
      ahead: 1,
      files_changed: 1,
      additions: 3,
      deletions: 1,
      files: [{ path: 'src/pages/index.tsx', additions: 3, deletions: 1, status: 'modified' }],
      more: 0,
    }),
  },
  play: async ({ canvasElement }) => {
    await userEvent.click(await within(canvasElement).findByRole('button', { name: /53 files/ }));
    const pop = within(
      await within(document.body).findByRole('dialog', { name: 'Uncommitted changes' }),
    );
    await waitFor(() => expect(pop.getByText('acme/site')).toBeVisible());
    await expect(pop.getByText('and 50 more')).toBeVisible();
  },
};

/** 200 listed files scroll inside the popover, which fits the window. */
export const TwoHundredFiles: Story = {
  args: {
    value: git(
      app({
        files_changed: 250,
        additions: 250,
        deletions: 0,
        more: 50,
        files: Array.from({ length: 200 }, (_, n) => ({
          path: `src/generated/file-${String(n).padStart(3, '0')}.ts`,
          additions: 1,
          deletions: 0,
          status: 'untracked' as const,
        })),
      }),
    ),
  },
  play: async ({ canvasElement }) => {
    await userEvent.click(await within(canvasElement).findByRole('button', { name: /250 files/ }));
    const popup = await within(document.body).findByRole('dialog', {
      name: 'Uncommitted changes',
    });
    await waitFor(() => expect(within(popup).getByText('and 50 more')).toBeInTheDocument());
    await expect(popup.getBoundingClientRect().bottom).toBeLessThanOrEqual(window.innerHeight);
    // The list scrolls between the title and the footer, which stay in view.
    const list = within(popup).getByRole('group', { name: 'Changed files' });
    await expect(list.scrollHeight).toBeGreaterThan(list.clientHeight);
    await waitFor(() =>
      expect(within(popup).getByText(/Ask it in chat to commit now/)).toBeVisible(),
    );
    list.scrollTop = list.scrollHeight;
    await waitFor(() => expect(within(popup).getByText('and 50 more')).toBeVisible());
  },
};

export const CleanTree: Story = {
  args: { value: git(app({ files_changed: 0, additions: 0, deletions: 0, files: [] })) },
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).queryByRole('button')).toBeNull();
  },
};
