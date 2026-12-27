import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { resetMockInbox } from '@/mocks/inbox';
import { mockReview, resetMockReview } from '@/mocks/review';
import { resetMockTasks } from '@/mocks/tasks';
import { resetWorld, startApp, stopAllApps } from '@/test/journeys/widget-app';

// The review screen is a lazy chunk. Transform it once before the first test: on a cold Vite server
// in a full parallel run, its first load alone can outlast the first test's find timeout.
beforeAll(async () => {
  await Promise.all([
    import('@/shell/inbox/InboxScreen'),
    import('@/shell/review/ReviewQueue'),
    import('@/shell/review/ProposalDetail'),
  ]);
}, 60_000);
beforeEach(async () => {
  await resetWorld();
  resetMockTasks();
  resetMockInbox();
  resetMockReview();
});
afterEach(() => {
  stopAllApps();
});
afterAll(() => {
  vi.unstubAllEnvs();
});

it('uses the container width for list → detail → Back to review @SHL-FR-60', async () => {
  const app = await startApp('/inbox/review');
  app.container.style.width = '800px';
  const list = await screen.findByRole('list', { name: 'Review proposals' });
  expect(list).toBeVisible();
  await userEvent.click(within(list).getByRole('link', { name: /^Open PC-1:/ }));
  const detail = await screen.findByRole('region', { name: 'Proposal detail' });
  await within(detail).findByRole('heading', { name: 'PC-1' });
  expect(detail).toBeVisible();
  expect(list).not.toBeVisible();
  await userEvent.click(screen.getByRole('link', { name: 'Back to review' }));
  await waitFor(() => expect(list).toBeVisible());
  expect(screen.queryByRole('region', { name: 'Proposal detail' })).toBeNull();
  app.container.style.width = '1200px';
  await userEvent.click(within(list).getByRole('link', { name: /^Open PC-2:/ }));
  expect(await screen.findByRole('heading', { name: 'PC-2' })).toBeVisible();
  expect(list).toBeVisible();
  expect(screen.getByText('Back to review')).not.toBeVisible();
});

it('keeps a proposal open when it leaves the pending list @SHL-FR-60', async () => {
  const app = await startApp('/inbox/review?item=PC-1');
  app.container.style.width = '1200px';
  const list = await screen.findByRole('list', { name: 'Review proposals' });
  expect(await screen.findByRole('heading', { name: 'PC-1' })).toBeVisible();
  const proposal = mockReview.items.get('PC-1');
  if (!proposal) throw new Error('Missing PC-1');
  proposal.state = 'rejected';
  const { emitNotify } = await import('@/mocks/realtime');
  emitNotify('user:me', { kind: 'review.proposal.rejected' });
  await waitFor(() => {
    expect(within(list).queryByRole('link', { name: /^Open PC-1:/ })).toBeNull();
  });
  expect(screen.getByRole('heading', { name: 'PC-1' })).toBeVisible();
  await waitFor(() => {
    expect(screen.getByRole('region', { name: 'Proposal detail' })).toHaveTextContent('Rejected');
  });
});
