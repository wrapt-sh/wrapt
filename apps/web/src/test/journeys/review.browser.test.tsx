import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { page } from 'vitest/browser';
import { resetMockInbox } from '@/mocks/inbox';
import {
  addMockPendingProposal,
  mockReview,
  moveTarget,
  resetMockReview,
  settleOps,
} from '@/mocks/review';
import { resetMockTasks } from '@/mocks/tasks';
import { MAYA, connected, resetWorld, startApp, stopAllApps } from './widget-app';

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
  await resetWorld(MAYA);
  resetMockTasks();
  resetMockInbox();
  resetMockReview();
  await page.viewport(1440, 900);
});
afterEach(async () => {
  stopAllApps();
  await page.viewport(1440, 900);
});
afterAll(() => {
  vi.unstubAllEnvs();
});

type User = ReturnType<typeof userEvent.setup>;
const originalTitle = 'Prepare the product demo';
const proposedTitle = 'Acme launch task';
const editedTitle = 'Acme launch reviewed by Maya';
const detail = () => within(screen.getByRole('region', { name: 'Proposal detail' }));
const list = () => within(screen.getByRole('list', { name: 'Review proposals' }));
const proposalName = (key: string) => new RegExp(`^Open ${key}:`);
const sections = () => within(screen.getByRole('navigation', { name: 'Inbox sections' }));

async function openProposal(user: User, key: string) {
  const queue = await screen.findByRole('list', { name: 'Review proposals' });
  await user.click(await within(queue).findByRole('link', { name: proposalName(key) }));
  await screen.findByRole('region', { name: 'Proposal detail' });
  await detail().findByRole('heading', { name: key });
}
// The queue is reached through the Inbox's Review tab; the module rail has no Review button.
async function openReviewQueue(user: User) {
  await user.click(await screen.findByRole('link', { name: /^Inbox/ }));
  const inboxSections = within(await screen.findByRole('navigation', { name: 'Inbox sections' }));
  await user.click(await inboxSections.findByRole('link', { name: /^Review(?: \d+)?$/ }));
  await screen.findByRole('list', { name: 'Review proposals' });
}
async function chooseState(user: User, state: string) {
  await user.click(screen.getByRole('combobox', { name: 'State' }));
  await user.click(await screen.findByRole('option', { name: state }));
}
/** Follow the target chip through its peek to the task page in the same app. */
async function openTask(user: User, ref: string) {
  const chip = detail().getAllByRole('link', { name: ref })[0];
  if (!chip) throw new Error(`Missing target chip ${ref}`);
  await user.click(chip);
  await user.click(await screen.findByRole('link', { name: 'Open full page' }));
}
async function editAndApprove(user: User, title: string) {
  await user.click(await detail().findByRole('button', { name: 'Edit & approve' }));
  const dialog = within(await screen.findByRole('dialog', { name: 'Edit & approve' }));
  const input = dialog.getByRole('textbox', { name: 'Title' });
  await user.clear(input);
  await user.type(input, title);
  await user.click(dialog.getByRole('button', { name: 'Edit & approve' }));
}
async function confirmRevert(user: User) {
  await user.click(await detail().findByRole('button', { name: 'Revert' }));
  const dialog = within(await screen.findByRole('dialog', { name: 'Revert this change?' }));
  await user.click(dialog.getByRole('button', { name: 'Revert' }));
}
async function expectState(state: string) {
  await waitFor(() => {
    expect(
      screen.queryByRole('dialog', {
        name: /^(Edit & approve|Reject proposal|Revert this change\?)$/,
      }),
    ).toBeNull();
  });
  expect(await detail().findByText(state, { exact: true })).toBeVisible();
}

describe('review decisions over the MSW worker and socket in Chromium', () => {
  it('@SHL-FR-60 @SHL-FR-61 @SHL-FR-62 @SHL-FR-64 approves a field change and reverts it without reloading', async () => {
    const user = userEvent.setup();
    await startApp('/tasks/T-1');
    expect(await screen.findByRole('heading', { name: originalTitle })).toBeVisible();
    await connected();
    await openReviewQueue(user);
    expect(list().getByRole('link', { name: proposalName('PC-1') })).toBeVisible();
    await openProposal(user, 'PC-1');

    const diff = within(await detail().findByRole('table', { name: 'Proposed field changes' }));
    const title = within(diff.getByRole('row', { name: /^Title / }));
    expect(title.getByRole('rowheader', { name: 'Title' })).toBeVisible();
    expect(title.getByRole('cell', { name: new RegExp(originalTitle) })).toBeVisible();
    expect(title.getByRole('cell', { name: new RegExp(proposedTitle) })).toBeVisible();
    const sources = within(detail().getByRole('region', { name: 'Sources' }));
    expect(sources.getByRole('link', { name: 'Acme company profile' })).toHaveAttribute(
      'href',
      'https://www.acme.example/about',
    );
    expect(sources.getByRole('link', { name: 'Acme funding announcement' })).toHaveAttribute(
      'href',
      'https://news.example/acme-raises',
    );
    expect(sources.getByText('Acme has introduced a new product for small teams.')).toBeVisible();

    await user.click(detail().getByRole('button', { name: 'Approve' }));
    await expectState('Applied');
    await openTask(user, 'T-1');
    expect(await screen.findByRole('heading', { name: proposedTitle })).toBeVisible();
    await openReviewQueue(user);
    await chooseState(user, 'Applied');
    await openProposal(user, 'PC-1');
    await confirmRevert(user);
    await expectState('Reverted');
    await openTask(user, 'T-1');
    expect(await screen.findByRole('heading', { name: originalTitle })).toBeVisible();
  }, 15_000);

  it('@SHL-FR-61 @SHL-FR-62 @SHL-FR-66 edits and approves while preserving the original proposal and reviewer record', async () => {
    const user = userEvent.setup();
    await startApp('/inbox/review');
    await openProposal(user, 'PC-1');
    await editAndApprove(user, editedTitle);
    await expectState('Applied');
    const record = within(detail().getByRole('region', { name: 'Decision record' }));
    expect(record.getByText('Edited by reviewer')).toBeVisible();
    expect(record.getByText('Maya Lind')).toBeVisible();
    const diff = within(detail().getByRole('table', { name: 'Proposed field changes' }));
    expect(diff.getByRole('cell', { name: new RegExp(editedTitle) })).toHaveTextContent(
      `Originally proposed: ${proposedTitle}`,
    );
    expect(diff.getByText(editedTitle, { exact: true })).toBeVisible();
    await openTask(user, 'T-1');
    expect(await screen.findByRole('heading', { name: editedTitle })).toBeVisible();
  });

  it('@SHL-FR-62 rejects with a reason and note and resolves the Needs action request', async () => {
    const user = userEvent.setup();
    await startApp('/inbox/needs_action');
    const inbox = await screen.findByRole('grid', { name: 'Inbox items' });
    expect(within(inbox).getByText('Review PC-2', { exact: true })).toBeVisible();
    await openReviewQueue(user);
    await openProposal(user, 'PC-2');
    await user.click(await detail().findByRole('button', { name: 'Reject' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Reject proposal' }));
    await user.click(dialog.getByRole('combobox', { name: 'Reason' }));
    await user.click(await screen.findByRole('option', { name: 'Not needed' }));
    await user.type(
      dialog.getByRole('textbox', { name: 'Note (optional)' }),
      'The guide is already clear.',
    );
    await user.click(dialog.getByRole('button', { name: 'Reject' }));
    await expectState('Rejected');
    const record = within(detail().getByRole('region', { name: 'Decision record' }));
    expect(record.getByText('Not needed', { exact: true })).toBeVisible();
    expect(record.getByText('The guide is already clear.')).toBeVisible();
    await waitFor(() => {
      expect(list().queryByRole('link', { name: proposalName('PC-2') })).toBeNull();
    });
    await user.click(sections().getByRole('link', { name: /^Needs action(?: \d+)?$/ }));
    const needsAction = await screen.findByRole('grid', { name: 'Inbox items' });
    expect(within(needsAction).getByText('Review PC-1', { exact: true })).toBeVisible();
    expect(within(needsAction).queryByText('Review PC-2', { exact: true })).toBeNull();
  });

  it('@SHL-FR-62 @SHL-FR-63 reviews a stale target again and keeps the edited title', async () => {
    moveTarget('T-1');
    const user = userEvent.setup();
    await startApp('/inbox/review');
    await openProposal(user, 'PC-1');
    await editAndApprove(user, editedTitle);
    const recovery = within(await screen.findByRole('region', { name: 'Review again' }));
    const values = within(recovery.getByRole('table', { name: 'Current and proposed values' }));
    const row = within(values.getByRole('row', { name: /^Title / }));
    expect(row.getAllByRole('cell').map((cell) => cell.textContent)).toEqual([
      originalTitle,
      editedTitle,
    ]);
    // Leave recovery once to inspect the target itself: the stale decision applied nothing.
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    await expectState('Pending');
    expect(detail().queryByRole('region', { name: 'Application record' })).toBeNull();
    await openTask(user, 'T-1');
    expect(await screen.findByRole('heading', { name: originalTitle })).toBeVisible();
    await openReviewQueue(user);
    await openProposal(user, 'PC-1');
    await editAndApprove(user, editedTitle);
    const retry = within(await screen.findByRole('region', { name: 'Review again' }));
    expect(retry.getByRole('cell', { name: editedTitle })).toBeVisible();
    await user.click(retry.getByRole('button', { name: 'Approve against current' }));
    await expectState('Applied');
    await openTask(user, 'T-1');
    expect(await screen.findByRole('heading', { name: editedTitle })).toBeVisible();
  });

  it('@SHL-FR-62 @SHL-FR-63 retries a stale failed proposal against the current target', async () => {
    moveTarget('T-2');
    const user = userEvent.setup();
    await startApp('/inbox/review?state=failed');
    await openProposal(user, 'PC-4');
    await user.click(await detail().findByRole('button', { name: 'Retry' }));
    const recovery = within(await screen.findByRole('region', { name: 'Review again' }));
    const row = within(recovery.getByRole('row', { name: /^Title / }));
    expect(row.getAllByRole('cell').map((cell) => cell.textContent)).toEqual([
      'Try the new onboarding',
      'A reviewed task title',
    ]);
    expect(detail().getByText('Could not apply', { exact: true })).toBeVisible();
    expect(recovery.queryByRole('button', { name: 'Approve against current' })).toBeNull();
    await user.click(recovery.getByRole('button', { name: 'Retry against current' }));
    await expectState('Applied');
    await openTask(user, 'T-2');
    expect(await screen.findByRole('heading', { name: 'A reviewed task title' })).toBeVisible();
  });

  it('@SHL-FR-60 @SHL-FR-64 finds an automatically applied proposal, reads its guards and reverts', async () => {
    const user = userEvent.setup();
    await startApp('/inbox/review');
    await screen.findByRole('list', { name: 'Review proposals' });
    await chooseState(user, 'Applied automatically');
    await openProposal(user, 'PC-9');
    await expectState('Applied automatically');
    const guards = within(detail().getByRole('region', { name: 'Guard results' }));
    expect(guards.getAllByRole('listitem').map((guard) => guard.textContent)).toEqual([
      'only_empty_fields: Passed',
      'min_sources: Passed',
    ]);
    await confirmRevert(user);
    await expectState('Reverted');
  });

  it('@SHL-FR-64 shows the current target values on a revert conflict and stays applied', async () => {
    moveTarget('T-3');
    const user = userEvent.setup();
    await startApp('/inbox/review?state=applied');
    await openProposal(user, 'PC-5');
    await confirmRevert(user);
    await screen.findByRole('region', { name: 'Proposal detail' });
    expect(
      await detail().findByRole('heading', {
        name: "Can't revert: the target changed after this was applied",
      }),
    ).toBeVisible();
    const current = within(detail().getByRole('region', { name: 'Current target values' }));
    expect(current.getByText('title', { exact: true })).toBeVisible();
    expect(current.getByText('Follow up with Northstar', { exact: true })).toBeVisible();
    await expectState('Applied');
    expect(detail().queryByText('Reverted', { exact: true })).toBeNull();
  });

  it('@SHL-FR-64 a created entity that changed cannot be reverted and shows its current values', async () => {
    const user = userEvent.setup();
    await startApp('/inbox/review');
    await openProposal(user, 'PC-3');
    await user.click(await detail().findByRole('button', { name: 'Approve' }));
    await expectState('Applied');
    const ref = mockReview.items.get('PC-3')?.applied?.created_ref;
    if (!ref) throw new Error('Missing created task');
    expect(detail().getByRole('link', { name: ref })).toBeVisible();
    moveTarget(ref);
    await confirmRevert(user);
    // The modal confirmation hides the page until the 409 closes it; wait through `screen`.
    await screen.findByRole('region', { name: 'Proposal detail' });
    const current = within(await detail().findByRole('region', { name: 'Current target values' }));
    expect(current.getByText('title', { exact: true })).toBeVisible();
    expect(current.getByText('Launch checklist', { exact: true })).toBeVisible();
    expect(current.getByText('status', { exact: true })).toBeVisible();
    expect(current.getByText('todo', { exact: true })).toBeVisible();
    await expectState('Applied');
    expect(detail().queryByText('Reverted', { exact: true })).toBeNull();
  });

  it('@SHL-FR-62 retries an apply failure from its Inbox panel', async () => {
    mockReview.failNextApply = true;
    const user = userEvent.setup();
    await startApp('/inbox/review');
    await openProposal(user, 'PC-1');
    await connected();
    await user.click(await detail().findByRole('button', { name: 'Approve' }));
    await expectState('Could not apply');
    await user.click(sections().getByRole('link', { name: /^All(?: \d+)?$/ }));
    const inbox = within(await screen.findByRole('grid', { name: 'Inbox items' }));
    await user.click(await inbox.findByText('PC-1 could not be applied', { exact: true }));
    const panel = within(await screen.findByRole('region', { name: 'Proposal application' }));
    expect(await panel.findByText('apply_failed', { exact: true })).toBeVisible();
    expect(panel.getByText('The mock worker could not finish this operation.')).toBeVisible();
    await user.click(panel.getByRole('button', { name: 'Retry' }));
    expect(await panel.findByText('Applied', { exact: true })).toBeVisible();
    expect(panel.queryByRole('button', { name: 'Retry' })).toBeNull();
  });

  it('@SHL-FR-62 polls a running retry to completion even without a notice', async () => {
    mockReview.holdOps = true;
    const user = userEvent.setup();
    await startApp('/inbox/review?state=failed');
    await openProposal(user, 'PC-4');
    await connected();
    await user.click(await detail().findByRole('button', { name: 'Retry' }));
    expect(await detail().findByText('Retrying…', { exact: true })).toBeVisible();
    expect(detail().queryByRole('group', { name: 'Proposal actions' })).toBeNull();
    settleOps({ outcome: 'success', notify: false });
    expect(await detail().findByText('Applied', { exact: true }, { timeout: 7000 })).toBeVisible();
    expect(detail().queryByText('Retrying…', { exact: true })).toBeNull();
    const actions = within(detail().getByRole('group', { name: 'Proposal actions' }));
    expect(actions.getAllByRole('button').map((button) => button.textContent)).toEqual(['Revert']);
  }, 12_000);

  it('@SHL-FR-56 @SHL-FR-60 a live pending proposal arrives without moving the selection', async () => {
    const user = userEvent.setup();
    await startApp('/inbox/review');
    await openProposal(user, 'PC-3');
    await connected();
    const selected = list().getByRole('link', { name: proposalName('PC-3'), current: true });
    const arrival = addMockPendingProposal();
    expect(await list().findByRole('link', { name: proposalName(arrival.key) })).toBeVisible();
    expect(list().getByRole('link', { current: true })).toBe(selected);
    expect(detail().getByRole('heading', { name: 'PC-3' })).toBeVisible();
  });

  it('@SHL-FR-57 keeps test proposals out of the queue and Inbox and marks a direct reference without actions', async () => {
    const user = userEvent.setup();
    await startApp('/inbox/review?test=1');
    await screen.findByRole('list', { name: 'Review proposals' });
    expect(list().getByRole('link', { name: proposalName('PC-1') })).toBeVisible();
    expect(list().queryByRole('link', { name: proposalName('PC-6') })).toBeNull();
    await user.click(sections().getByRole('link', { name: /^All(?: \d+)?$/ }));
    const inbox = within(await screen.findByRole('grid', { name: 'Inbox items' }));
    expect(inbox.getByText('Review PC-1', { exact: true })).toBeVisible();
    expect(inbox.queryByText(/PC-6/)).toBeNull();
    // Follow a shared direct URL, as a person opening it in a fresh document would.
    stopAllApps();
    await startApp('/inbox/review?item=PC-6');
    await screen.findByRole('region', { name: 'Proposal detail' });
    expect(
      await detail().findByText(
        "Test proposal: recorded only by a test run; it can't be approved or applied",
      ),
    ).toBeVisible();
    expect(detail().getByText('Test', { exact: true })).toBeVisible();
    expect(detail().queryByRole('group', { name: 'Proposal actions' })).toBeNull();
    expect(
      detail().queryByRole('button', { name: /Approve|Edit & approve|Reject|Retry|Revert/ }),
    ).toBeNull();
    await screen.findByRole('list', { name: 'Review proposals' });
    expect(list().queryByRole('link', { name: proposalName('PC-6') })).toBeNull();
  });

  it('@SHL-FR-60 @SHL-FR-62 makes a phone decision at 390 × 844 and returns to the list', async () => {
    await page.viewport(390, 844);
    const user = userEvent.setup();
    await startApp('/inbox');
    await screen.findByRole('navigation', { name: 'Inbox sections' });
    await user.click(sections().getByRole('link', { name: /^Review(?: \d+)?$/ }));
    await openProposal(user, 'PC-2');
    expect(screen.queryByRole('list', { name: 'Review proposals' })).toBeNull();
    expect(screen.getByRole('region', { name: 'Proposal detail' })).toBeVisible();
    await user.click(await detail().findByRole('button', { name: 'Approve' }));
    await expectState('Applied');
    await user.click(screen.getByRole('link', { name: 'Back to review' }));
    expect(await screen.findByRole('list', { name: 'Review proposals' })).toBeVisible();
    expect(screen.queryByRole('region', { name: 'Proposal detail' })).toBeNull();
    expect(list().queryByRole('link', { name: proposalName('PC-2') })).toBeNull();
  });
});
