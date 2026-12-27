import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { cleanup, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ChangesChip } from './ChangesChip';
import type { GitRepoStatus, ThreadGit } from '../types';

/*
 * The changes chip (TC8): "n files +a −d", hidden on a clean tree; the popover lists the files
 * per repo and refetches the thread when it opens. Fictional data only.
 */
afterEach(cleanup);

const repo = (extra: Partial<GitRepoStatus> = {}): GitRepoStatus => ({
  repo: 'acme/app',
  branch: 'feat/qc-pr-comment',
  ahead: 0,
  files_changed: 3,
  additions: 103,
  deletions: 9,
  files: [
    { path: 'internal/gate/comment.go', additions: 62, deletions: 9, status: 'modified' },
    { path: 'internal/gate/comment_test.go', additions: 41, deletions: 0, status: 'modified' },
    {
      path: 'internal/gate/testdata/comment-19.golden',
      additions: 0,
      deletions: 0,
      status: 'untracked',
    },
  ],
  more: 0,
  ...extra,
});
const git = (...repos: GitRepoStatus[]): ThreadGit => ({
  repos,
  reported_at: '2026-12-04T10:00:00.000Z',
});

function show(value: ThreadGit | null | undefined) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const refetch = vi.spyOn(client, 'invalidateQueries').mockResolvedValue();
  const view = render(
    <QueryClientProvider client={client}>
      <ChangesChip threadKey="TH-1" git={value} />
    </QueryClientProvider>,
  );
  return { ...view, refetch };
}
const chip = () => screen.getByRole('button', { name: /file/ });

describe('the changes chip', () => {
  it('reads the files and the sums of one repo', () => {
    show(git(repo()));
    expect(chip()).toHaveTextContent('3 files');
    expect(chip()).toHaveTextContent('+103');
    expect(chip()).toHaveTextContent('−9');
    expect(chip()).toHaveAttribute('title', 'Uncommitted changes');
  });

  it('says "1 file" for one file', () => {
    show(git(repo({ files_changed: 1, additions: 4, deletions: 2, files: [] })));
    expect(chip()).toHaveTextContent('1 file');
    expect(chip()).not.toHaveTextContent('1 files');
  });

  it('sums over several repos', () => {
    show(
      git(
        repo(),
        repo({ repo: 'acme/site', files_changed: 2, additions: 7, deletions: 5, files: [] }),
      ),
    );
    expect(chip()).toHaveTextContent('5 files');
    expect(chip()).toHaveTextContent('+110');
    expect(chip()).toHaveTextContent('−14');
  });

  it('renders nothing without git or on a clean tree', () => {
    const none = show(null);
    expect(none.container).toBeEmptyDOMElement();
    none.unmount();
    const unset = show(undefined);
    expect(unset.container).toBeEmptyDOMElement();
    unset.unmount();
    const clean = show(git(repo({ files_changed: 0, additions: 0, deletions: 0, files: [] })));
    expect(clean.container).toBeEmptyDOMElement();
  });

  it('lists each file with its counts in the popover', async () => {
    const user = userEvent.setup();
    show(git(repo()));
    await user.click(chip());
    const pop = within(await screen.findByRole('dialog', { name: 'Uncommitted changes' }));
    expect(pop.getByText('Uncommitted changes')).toBeVisible();
    const row = pop.getByText('internal/gate/comment.go').closest('li');
    expect(row).toHaveTextContent('+62');
    expect(row).toHaveTextContent('−9');
    expect(pop.getByText('internal/gate/comment_test.go')).toBeVisible();
    // One repo: no repo heading, no "more" line.
    expect(pop.queryByText('acme/app')).toBeNull();
    expect(pop.queryByText(/more$/)).toBeNull();
    expect(
      pop.getByText('The agent commits as it finishes each step. Ask it in chat to commit now.'),
    ).toBeVisible();
    // The rows are not controls.
    expect(pop.queryByRole('button')).toBeNull();
  });

  it('groups by repo and says how many files are not listed', async () => {
    const user = userEvent.setup();
    show(
      git(
        repo({ files_changed: 53, more: 50 }),
        repo({
          repo: 'acme/site',
          branch: null,
          files_changed: 1,
          additions: 3,
          deletions: 1,
          files: [{ path: 'src/pages/index.tsx', additions: 3, deletions: 1, status: 'modified' }],
        }),
      ),
    );
    await user.click(chip());
    const pop = within(await screen.findByRole('dialog', { name: 'Uncommitted changes' }));
    expect(pop.getByText('acme/app')).toBeVisible();
    expect(pop.getByText('acme/site')).toBeVisible();
    expect(pop.getByText('and 50 more')).toBeVisible();
    expect(pop.getAllByText(/^and \d+ more$/)).toHaveLength(1);
    expect(pop.getByText('src/pages/index.tsx')).toBeVisible();
  });

  it('refetches the thread when the popover opens', async () => {
    const user = userEvent.setup();
    const { refetch } = show(git(repo()));
    expect(refetch).not.toHaveBeenCalled();
    await user.click(chip());
    await screen.findByRole('dialog', { name: 'Uncommitted changes' });
    expect(refetch).toHaveBeenCalledTimes(1);
    expect(refetch).toHaveBeenCalledWith({ queryKey: ['threads', 'entity', 'TH-1'] });
  });
});
