import { onlineManager } from '@tanstack/react-query';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { delay, http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it, vi } from 'vitest';
import * as notifications from '@/data/notify';
import { mockInbox } from '@/mocks/inbox';
import { mockReview, moveTarget, seedMockMailProposals, settleOps } from '@/mocks/review';
import { mockTasks } from '@/mocks/tasks';
import { runAxe } from '@/test/axe';
import { inboxServer, inboxUser, openInbox, required } from '@/test/inbox-app';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { ApplyFailedPanel } from './ApplyFailedPanel';
import { invalidateReview } from './api';
import { posts, proposal, renderReview, setupReviewTests } from './detail-test-support';

setupReviewTests();
afterEach(() => {
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  vi.useRealTimers();
  vi.restoreAllMocks();
});
const panel = () => within(screen.getByRole('region', { name: 'Proposal application' }));
const renderPanel = () => renderReview(<ApplyFailedPanel proposalKey="PC-4" />);

describe('Inbox apply failure @SHL-FR-62', () => {
  it('offers no Retry for a send that failed with an unknown outcome and says to check Sent', async () => {
    seedMockMailProposals();
    await renderReview(<ApplyFailedPanel proposalKey="PC-49" />);
    await screen.findByText('outcome_unknown');
    expect(panel().getByText('Check your Sent folder before sending again.')).toBeVisible();
    expect(panel().queryByRole('button', { name: 'Retry' })).toBeNull();
    expect(posts()).toHaveLength(0);
  });

  it('says to check the record when nobody knows whether another change was done', async () => {
    const p = proposal('PC-4');
    p.error = { code: 'outcome_unknown', message: 'The plugin does not know.' };
    await renderReview(<ApplyFailedPanel proposalKey="PC-4" />);
    await screen.findByText('outcome_unknown');
    expect(
      panel().getByText(
        'Nobody knows whether this was done. Check the record before you propose it again.',
      ),
    ).toBeVisible();
    expect(panel().queryByText('Check your Sent folder before sending again.')).toBeNull();
    expect(panel().queryByRole('button', { name: 'Retry' })).toBeNull();
  });

  it('offers Retry for PC-4 addressed by its UUID', async () => {
    const { id, version } = proposal('PC-4');
    await renderReview(<ApplyFailedPanel proposalKey={id} />);
    await screen.findByText('apply_unknown');
    await userEvent.click(panel().getByRole('button', { name: 'Retry' }));
    await waitFor(() => expect(panel().getByRole('status')).toHaveTextContent('Applied'));
    expect(posts()[0]).toMatchObject({
      path: `/api/v1/review/proposals/${id}:retry`,
      ifMatch: `"${String(version)}"`,
    });
  });

  it('opens PC-4 in All with its error, proposal link and a Retry that sends preconditions and applies', async () => {
    const failed = required(
      [...required(mockInbox.items.get(inboxUser.id)).values()].find(
        (item) => item.type_id === 'review.apply_failed' && item.source_ref === 'PC-4',
      ),
    );
    const version = proposal('PC-4').version;
    const { container } = await openInbox(`/inbox/all?item=${failed.id}`);
    expect(await screen.findByText('apply_unknown')).toBeVisible();
    expect(panel().getByText('The worker stopped before confirming the change.')).toBeVisible();
    expect(panel().getByRole('link', { name: 'Open proposal' })).toHaveAttribute(
      'href',
      '/inbox/review?item=PC-4',
    );
    await userEvent.click(panel().getByRole('button', { name: 'Retry' }));
    await waitFor(() => expect(panel().getByRole('status')).toHaveTextContent('Applied'));
    expect(posts()).toHaveLength(1);
    expect(posts()[0]).toMatchObject({
      path: '/api/v1/review/proposals/PC-4:retry',
      ifMatch: `"${String(version)}"`,
      body: {},
    });
    expect(posts()[0]?.idempotencyKey).toBeTruthy();
    expect(panel().queryByRole('button', { name: 'Retry' })).toBeNull();
    expect(await runAxe(container)).toEqual([]);
  });

  it.each([
    ['success', 'Applied'],
    ['failure', 'Could not apply'],
  ] as const)(
    'shows Retrying without a button and polls every 3 s until silent %s settlement',
    async (outcome, label) => {
      vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
      mockReview.holdOps = true;
      const view = await renderPanel();
      fireEvent.click(await screen.findByRole('button', { name: 'Retry' }));
      await waitFor(() => expect(panel().getByRole('status')).toHaveTextContent('Retrying…'));
      expect(panel().queryByRole('button', { name: 'Retry' })).toBeNull();
      const reads = () => mockReview.requests.filter((r) => r.path.endsWith('/PC-4')).length;
      const before = reads();
      act(() => {
        settleOps({ outcome, notify: false });
      });
      await act(() => vi.advanceTimersByTimeAsync(2999));
      expect(reads()).toBe(before);
      await act(() => vi.advanceTimersByTimeAsync(1));
      await waitFor(() => expect(panel().getByRole('status')).toHaveTextContent(label));
      expect(reads()).toBe(before + 1);
      if (outcome === 'failure')
        expect(panel().getByRole('button', { name: 'Retry' })).toBeVisible();
      const settled = reads();
      await act(() => vi.advanceTimersByTimeAsync(9000));
      expect(reads()).toBe(settled);
      view.unmount();
      await act(() => vi.advanceTimersByTimeAsync(9000));
      expect(reads()).toBe(settled);
    },
  );

  it('stops polling and removes failure content on access loss', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
    proposal('PC-4').op = 'retry';
    await renderPanel();
    await screen.findByText('Retrying…');
    inboxServer.use(
      http.get('/api/v1/review/proposals/PC-4', () => new HttpResponse(null, { status: 403 })),
    );
    await act(() => vi.advanceTimersByTimeAsync(3000));
    expect(await screen.findByText("You don't have access to this proposal")).toBeVisible();
    expect(panel().queryByText('apply_unknown')).toBeNull();
    const reads = mockReview.requests.length;
    await act(() => vi.advanceTimersByTimeAsync(9000));
    expect(mockReview.requests).toHaveLength(reads);
  });

  it('keeps stale recovery after refetch and retries against current with a new request key @SHL-FR-63', async () => {
    moveTarget('T-2');
    const targetVersion = required(mockTasks.items.get('T-2')).version;
    await renderPanel();
    await userEvent.click(await screen.findByRole('button', { name: 'Retry' }));
    const recovery = await screen.findByRole('region', { name: 'Review again' });
    expect(
      within(recovery).getByRole('table', { name: 'Current and proposed values' }),
    ).toBeVisible();
    expect(panel().queryByRole('button', { name: 'Retry' })).toBeNull();
    expect(panel().queryByRole('button', { name: 'Approve against current' })).toBeNull();
    await act(() => invalidateReview());
    await userEvent.click(within(recovery).getByRole('button', { name: 'Retry against current' }));
    await waitFor(() => expect(panel().getByRole('status')).toHaveTextContent('Applied'));
    expect(posts()).toHaveLength(2);
    expect(posts().map((r) => r.path)).toEqual([
      '/api/v1/review/proposals/PC-4:retry',
      '/api/v1/review/proposals/PC-4:retry',
    ]);
    expect(posts()[1]?.body).toEqual({ target_version: targetVersion });
    expect(posts()[1]?.ifMatch).toBe(posts()[0]?.ifMatch);
    expect(posts()[1]?.idempotencyKey).not.toBe(posts()[0]?.idempotencyKey);
    expect(panel().queryByRole('region', { name: 'Review again' })).toBeNull();
  });

  it('hides a redacted error and offers no decision @SHL-FR-66', async () => {
    proposal('PC-4').redacted = true;
    await renderPanel();
    expect(
      await screen.findByText("Some details are hidden because they include data you can't access"),
    ).toBeVisible();
    expect(panel().queryByText('apply_unknown')).toBeNull();
    expect(panel().queryByText('The worker stopped before confirming the change.')).toBeNull();
    expect(panel().queryByRole('button', { name: 'Retry' })).toBeNull();
  });

  it.each(['generation', 'redacted', 'field', 'version', 'key'])(
    'discards stale recovery after %s changes @SHL-FR-63 @SHL-FR-66',
    async (cause) => {
      moveTarget('T-2');
      const view = await renderPanel();
      await userEvent.click(await screen.findByRole('button', { name: 'Retry' }));
      await screen.findByRole('region', { name: 'Review again' });
      const p = proposal('PC-4');
      if (cause === 'generation') {
        view.layer.generation.advance();
        view.rerenderContent(<ApplyFailedPanel proposalKey="PC-4" />);
      } else if (cause === 'key') {
        view.rerenderContent(<ApplyFailedPanel proposalKey="PC-1" />);
      } else {
        if (cause === 'redacted') p.redacted = true;
        if (cause === 'field' && p.diff?.class === 'entity_patch') p.diff.rows = [];
        if (cause === 'version') p.version += 1;
        await act(() => invalidateReview());
      }
      await waitFor(() => {
        expect(panel().queryByRole('region', { name: 'Review again' })).toBeNull();
      });
      expect(posts()).toHaveLength(1);
      if (cause === 'key') expect(panel().queryByRole('button')).toBeNull();
    },
  );

  it('drops a stale response after the authorization generation changes @SHL-FR-66', async () => {
    const toast = vi.spyOn(notifications, 'notify');
    moveTarget('T-2');
    const view = await renderPanel();
    mockReview.delayMs = 100;
    fireEvent.click(await screen.findByRole('button', { name: 'Retry' }));
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    view.layer.generation.advance();
    await act(async () => {
      await delay(180);
    });
    expect(panel().queryByRole('region', { name: 'Review again' })).toBeNull();
    expect(toast).not.toHaveBeenCalled();
  });

  it.each(['offline', 'maintenance'])('disables Retry under the %s write guard', async (mode) => {
    await renderPanel();
    await screen.findByRole('button', { name: 'Retry' });
    act(() => {
      if (mode === 'offline') onlineManager.setOnline(false);
      else maintenanceStore.getState().setMaintenance({ read_only: true });
    });
    expect(panel().getByRole('button', { name: 'Retry' })).toBeDisabled();
    expect(posts()).toHaveLength(0);
  });

  it('shows delayed loading, not-found and recoverable read errors like the detail', async () => {
    mockReview.delayMs = 600;
    const view = await renderPanel();
    expect(await screen.findByRole('status')).toHaveTextContent('Loading proposal');
    await screen.findByText('apply_unknown');
    mockReview.delayMs = 0;
    inboxServer.use(
      http.get('/api/v1/review/proposals/PC-4', () => new HttpResponse(null, { status: 404 })),
    );
    await act(() => invalidateReview());
    expect(await screen.findByText('Proposal not found')).toBeVisible();
    expect(panel().queryByText('apply_unknown')).toBeNull();
    inboxServer.use(
      http.get('/api/v1/review/proposals/PC-4', () => new HttpResponse(null, { status: 500 })),
    );
    await act(() => invalidateReview());
    expect(await screen.findByText('Could not load proposal')).toBeVisible();
    inboxServer.resetHandlers();
    await userEvent.click(panel().getByRole('button', { name: 'Retry' }));
    await screen.findByText('apply_unknown');
    view.unmount();
  });
});
