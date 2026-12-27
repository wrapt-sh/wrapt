import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { advanceMockRun, mockLoops, resetMockLoops } from '@/mocks/loops';
import { resetMockThreads } from '@/mocks/threads';
import { mockReview, resetMockReview, seedMockLoopProposals } from '@/mocks/review';
import { runAxe } from '../axe';
import { connected, resetWorld, startApp, stopAllApps } from './widget-app';

/*
 * The Loops journey over the MSW worker and socket in Chromium (AG7b D16): create a loop from the
 * digest template, test it, publish through Review access, run it now and watch the run finish,
 * approve and reject review items, pause with a reason and resume. Real clicks and keystrokes; the
 * run is stepped by hand (`autoplay` is off) so that every state is seen.
 */

beforeEach(async () => {
  await resetWorld();
  resetMockLoops();
  resetMockThreads();
  resetMockReview();
  seedMockLoopProposals();
});
afterEach(() => {
  stopAllApps();
});
afterAll(() => {
  vi.unstubAllEnvs();
});

const writes = (suffix: string) => mockLoops.writes.filter((w) => w.path.endsWith(suffix));
const created = () => writes('/api/v1/loops').filter((w) => w.method === 'POST');
const newestRun = (key: string) => {
  const run = mockLoops.loops.get(key)?.runs.at(-1);
  if (!run) throw new Error(`no run of ${key}`);
  return run;
};
const step = (key: string) => {
  const run = newestRun(key);
  act(() => {
    advanceMockRun(key, run.number);
  });
};

describe('Loops over the MSW worker in Chromium', () => {
  it('@LOOP-FR-01 creates a digest, tests it, publishes it, runs it, reviews and pauses it', async () => {
    const user = userEvent.setup();
    const app = await startApp('/loops');
    await connected();
    // Runs are stepped by hand here.
    mockLoops.autoplay = false;
    await screen.findByRole('heading', { level: 2, name: /./ }, { timeout: 15_000 });

    // Loops is a top-level menu item, not a tab of Threads; New loop sits in the view bar.
    const modules = within(screen.getByRole('navigation', { name: 'Modules' }));
    expect(modules.getByRole('link', { name: 'Loops' })).toHaveAttribute('aria-current', 'page');
    expect(screen.queryByRole('navigation', { name: /sections$/ })).toBeNull();

    // Create from the digest template.
    await user.click(await screen.findByRole('button', { name: 'New loop' }));
    const dialog = await screen.findByRole('dialog', { name: /loop$/ }, { timeout: 15_000 });
    // No reads picker: what a loop reads is not chosen here.
    expect(within(dialog).queryByRole('group', { name: 'It can read' })).toBeNull();
    expect(within(dialog).queryByRole('checkbox', { name: 'Web search' })).toBeNull();
    await user.click(await within(dialog).findByRole('button', { name: 'Weekly work digest' }));
    await user.click(within(dialog).getByRole('combobox', { name: 'Notes space' }));
    await user.click(await screen.findByRole('option', { name: 'Product' }));
    expect(await runAxe(dialog)).toEqual([]);
    await user.click(within(dialog).getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(created()).toHaveLength(1);
    });
    const key = [...mockLoops.loops.values()].at(-1)?.key ?? '';
    expect(key).toMatch(/^L-\d+$/);
    await screen.findByRole('button', { name: 'Test' }, { timeout: 15_000 });
    expect(mockLoops.loops.get(key)?.status).toBe('draft');

    // Test it: the run is queued, then running, then ends as a test.
    await user.click(await screen.findByRole('button', { name: 'Test' }));
    await waitFor(() => {
      expect(writes(`/loops/${key}:run`)).toHaveLength(1);
    });
    expect(writes(`/loops/${key}:run`)[0]?.body).toEqual({ mode: 'test', version: 'draft' });
    const history = await screen.findByRole('table', { name: 'Run history' });
    await within(history).findByText('Queued');
    step(key);
    await within(history).findByText('Running');
    step(key);
    await waitFor(() => {
      expect(within(history).queryByText('Running')).toBeNull();
    });
    expect(newestRun(key).status).toBe('test');

    // Publish through Review access.
    await user.click(await screen.findByRole('button', { name: 'Publish v1' }));
    const access = await screen.findByRole('dialog', { name: 'Review access' });
    expect(await within(access).findByText('Publishing activates the loop.')).toBeVisible();
    const publish = within(access).getByRole('button', { name: 'Publish v1' });
    await waitFor(() => {
      expect(publish).toBeEnabled();
    });
    await user.click(publish);
    await waitFor(() => {
      expect(writes(`/loops/${key}:publish`)).toHaveLength(1);
    });
    await waitFor(() => {
      expect(mockLoops.loops.get(key)?.status).toBe('active');
    });

    // Run now, and watch the run finish.
    const runNow = await screen.findByRole('button', { name: 'Run now' });
    await waitFor(() => {
      expect(runNow).toBeEnabled();
    });
    await user.click(runNow);
    await waitFor(() => {
      expect(writes(`/loops/${key}:run`)).toHaveLength(2);
    });
    expect(writes(`/loops/${key}:run`)[1]?.body).toEqual({ mode: 'normal', version: 'current' });
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Run now' })).toBeDisabled();
    });
    step(key);
    step(key);
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Run now' })).toBeEnabled();
    });
    expect(newestRun(key).status).toBe('succeeded');

    // Pause with a reason, then resume.
    await user.click(await screen.findByRole('button', { name: 'Pause' }));
    const pause = await screen.findByRole('dialog', { name: 'Pause this loop' });
    await user.type(within(pause).getByRole('textbox', { name: 'Reason' }), 'Vendor outage');
    await user.click(within(pause).getByRole('button', { name: 'Pause loop' }));
    expect(await screen.findByText(/by Maya Lind: Vendor outage/)).toBeVisible();
    expect(writes(`/loops/${key}:pause`)[0]?.body).toMatchObject({ reason: 'Vendor outage' });
    await user.click(await screen.findByRole('button', { name: 'Resume' }));
    await screen.findByRole('button', { name: 'Pause' });
    expect(screen.queryByText(/Vendor outage/)).toBeNull();
    expect(await runAxe(app.container)).toEqual([]);
  }, 120_000);

  it('@LOOP-FR-30 approves and rejects review items on the loop page', async () => {
    const user = userEvent.setup();
    await startApp('/loops/L-1');
    await connected();
    mockLoops.autoplay = false;
    const panel = await screen.findByRole(
      'region',
      { name: 'Waiting for review' },
      { timeout: 15_000 },
    );
    await within(panel).findByRole('rowgroup', { name: 'Proposal PC-14' });
    const decisions = (key: string) =>
      mockReview.requests.filter((r) => r.method === 'POST' && r.path.includes(`/${key}:`));

    await user.click(
      within(await within(panel).findByRole('rowgroup', { name: 'Proposal PC-14' })).getByRole(
        'button',
        { name: 'Accept' },
      ),
    );
    await waitFor(() => {
      expect(decisions('PC-14')[0]?.path).toBe('/api/v1/review/proposals/PC-14:approve');
    });
    await waitFor(() => {
      expect(screen.queryByRole('rowgroup', { name: 'Proposal PC-14' })).toBeNull();
    });

    await user.click(
      within(await within(panel).findByRole('rowgroup', { name: 'Proposal PC-15' })).getByRole(
        'button',
        { name: 'Reject' },
      ),
    );
    const dialog = await screen.findByRole('dialog', { name: 'Reject this change' });
    await user.selectOptions(
      within(dialog).getByRole('combobox', { name: 'Reason' }),
      'low_quality',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Reject' }));
    await waitFor(() => {
      expect(decisions('PC-15')[0]?.path).toBe('/api/v1/review/proposals/PC-15:reject');
    });
    await waitFor(() => {
      expect(screen.queryByRole('rowgroup', { name: 'Proposal PC-15' })).toBeNull();
    });
  }, 120_000);
});
