import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockInbox, raiseMockItem, resetMockInbox, type MockInboxItem } from '@/mocks/inbox';
import { mockThreads } from '@/mocks/threads';
import { open, setupThreadsWorld } from './harness';

/* The Threads inbox renderers (AG6b F3, D14): the thread chip and one action per item type. */
setupThreadsWorld();

const MAYA = MOCK_USERS[0]?.user.id ?? '';
const raise = (partial: Partial<MockInboxItem>) =>
  raiseMockItem(MAYA, { class: 'action_item', primary_action: 'custom', ...partial });
const row = async (title: string) =>
  (await screen.findByText(title)).closest('[role=row]') as HTMLElement;

beforeEach(() => {
  mockInbox.items.get(MAYA)?.clear();
});

describe('the item types', () => {
  it('seeds a waiting and an approval item in the dev mock', async () => {
    resetMockInbox();
    await open('/inbox');
    const waiting = await row('Interim read on AB-14 pricing test is waiting for your reply');
    expect(within(waiting).getByText('TH-2')).toBeVisible();
    const approval = await row('Quality Check: failing tests needs your approval to run a command');
    expect(await within(approval).findByRole('link', { name: 'Review' })).toHaveAttribute(
      'href',
      '/threads/TH-1',
    );
  });

  it('shows the seeded waiting item with its thread chip', async () => {
    mockInbox.items.get(MAYA)?.clear();
    raise({
      type_id: 'threads.waiting_for_reply',
      title: 'Interim read is waiting for your reply',
      subject_ref: 'TH-2',
      primary_action: 'reply',
    });
    await open('/inbox');
    const r = await row('Interim read is waiting for your reply');
    expect(within(r).getByText('TH-2')).toBeVisible();
    // The shell's own Reply button does the work for a reply item; the renderer adds no second one.
    expect(within(r).getAllByRole('button', { name: /^Reply/ })).toHaveLength(1);
  });

  it.each([
    ['threads.waiting_for_reply', 'Reply', 'TH-2', '/threads/TH-2'],
    ['threads.approval_requested', 'Review', 'TH-1', '/threads/TH-1'],
    ['threads.handover_requested', 'Accept', 'TH-6', '/threads/TH-6'],
    ['threads.ttl_warning', 'Open', 'TH-10', '/threads/TH-10'],
    ['threads.containment', 'Review', 'TH-1', '/threads/TH-1'],
  ])('%s offers %s', async (type, label, ref, href) => {
    raise({ type_id: type, title: `Item of ${type}`, subject_ref: ref });
    await open('/inbox');
    const r = await row(`Item of ${type}`);
    expect(await within(r).findByRole('link', { name: label })).toHaveAttribute('href', href);
    expect(within(r).getByText(ref)).toBeVisible();
  });

  it('opens the pool for an unhealthy account', async () => {
    raise({ type_id: 'threads.bucket_unhealthy', title: 'claude-pool-03 is unhealthy' });
    await open('/inbox');
    const r = await row('claude-pool-03 is unhealthy');
    expect(await within(r).findByRole('link', { name: 'Open pool' })).toHaveAttribute(
      'href',
      '/admin/threads.pool',
    );
  });

  it('retries a failed thread with the version it shows', async () => {
    const user = userEvent.setup();
    raise({ type_id: 'threads.failed', title: 'CRM enrichment failed', subject_ref: 'TH-7' });
    await open('/inbox');
    const r = await row('CRM enrichment failed');
    const version = mockThreads.threads.get('TH-7')?.thread.version;
    const retry = await within(r).findByRole('button', { name: 'Retry' });
    await waitFor(() => {
      expect(retry).toBeEnabled();
    });
    await user.click(retry);
    await waitFor(() => {
      expect(mockThreads.writes.at(-1)).toMatchObject({
        path: '/api/v1/threads/TH-7:retry',
        ifMatch: `"${String(version)}"`,
      });
    });
  });
});
