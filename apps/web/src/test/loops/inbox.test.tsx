import { screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { raiseMockItem, seedMockLoopInbox } from '@/mocks/inbox';
import { mockLoops } from '@/mocks/loops';
import { open, setupLoopsWorld } from './harness';

setupLoopsWorld();

const maya = (): string => {
  const entry = MOCK_USERS[0];
  if (!entry) throw new Error('fixture user missing');
  return entry.user.id;
};

const rowOf = async (title: string | RegExp): Promise<HTMLElement> => {
  const grid = await screen.findByRole('grid', { name: 'Inbox items' });
  const cell = await within(grid).findByText(title);
  return cell.closest('[role=row]') as HTMLElement;
};

describe('the seeded failed run (AG7b F2, D15)', () => {
  it('raises one loops.run_failed item for the failed run of L-1', () => {
    const item = seedMockLoopInbox();
    const failed = mockLoops.loops.get('L-1')?.runs.find((r) => r.status === 'failed');
    expect(item?.type_id).toBe('loops.run_failed');
    expect(item?.subject_ref).toBe(`L-1/run-${String(failed?.number)}`);
    expect(item?.severity).toBe('warn');
  });
});

describe('loops.run_failed (AG7b F2, D13)', () => {
  it('shows the run chip, the loop chip, the error class in words and Open run', async () => {
    const item = seedMockLoopInbox();
    if (!item?.subject_ref) throw new Error('no seeded item');
    const run = item.subject_ref;
    await open('/inbox');
    const row = await rowOf(/Run \[\[L-1\/run-\d+\]\] of \[\[L-1\]\] failed/);
    const chips = await within(row).findAllByRole('link');
    const hrefs = chips.map((c) => c.getAttribute('href'));
    expect(hrefs).toContain(`/r/${run}`);
    expect(hrefs).toContain('/r/L-1');
    // The run's error class is metadata; the executor error reads in words, never the raw code.
    expect(await within(row).findByText(/The run stopped on an error/)).toBeInTheDocument();
    expect(row.textContent).not.toMatch(/executor_error\b.*executor_error/);
    const link = within(row).getByRole('link', { name: 'Open run' });
    expect(link).toHaveAttribute('href', `/loops/L-1/runs/${run.split('run-')[1] ?? ''}`);
  });

  it('puts the timeout in words for a timed-out run', async () => {
    const timed = mockLoops.loops.get('L-1')?.runs.find((r) => r.status === 'failed');
    if (!timed) throw new Error('no failed run');
    seedMockLoopInbox();
    timed.status = 'timed_out';
    timed.error_class = 'timeout';
    await open('/inbox');
    const row = await rowOf(/Run \[\[L-1\/run-\d+\]\]/);
    expect(await within(row).findByText(/timed out/i)).toBeInTheDocument();
  });
});

describe('loops.auto_paused and loops.permission_revoked (AG7b F2, D13)', () => {
  const raise = (typeId: string, title: string) =>
    raiseMockItem(maya(), {
      type_id: typeId,
      class: 'alert',
      severity: 'bad',
      title,
      subject_ref: 'L-2',
      source_ref: null,
      primary_action: 'open',
      actor_kind: 'system',
      actor_user_id: null,
    });

  it('names the loop and the pause reason, and opens the loop', async () => {
    raise('loops.auto_paused', '[[L-2]] was paused after 3 failed runs');
    await open('/inbox');
    const row = await rowOf(/was paused after 3 failed runs/);
    expect(await within(row).findByText('Paused after 3 failed runs in a row')).toBeInTheDocument();
    expect(
      within(row)
        .getAllByRole('link')
        .map((c) => c.getAttribute('href')),
    ).toContain('/r/L-2');
    expect(within(row).getByRole('link', { name: 'Open loop' })).toHaveAttribute(
      'href',
      '/loops/L-2',
    );
  });

  it('says the owner lost access', async () => {
    raise('loops.permission_revoked', '[[L-2]] stopped: its owner lost access to what it uses');
    await open('/inbox');
    const row = await rowOf(/stopped: its owner lost access/);
    expect(await within(row).findByText('Stopped: the owner lost access')).toBeInTheDocument();
    expect(within(row).getByRole('link', { name: 'Open loop' })).toBeInTheDocument();
  });

  it('keeps the row clickable: its action link does not select the row', async () => {
    raise('loops.auto_paused', '[[L-2]] was paused after 3 failed runs');
    const { router } = await open('/inbox');
    const row = await rowOf(/was paused after 3 failed runs/);
    within(row).getByRole('link', { name: 'Open loop' }).click();
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/loops/L-2');
    });
  });
});
