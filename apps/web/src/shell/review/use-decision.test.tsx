import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import { delay, http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it, vi } from 'vitest';
import * as notifications from '@/data/notify';
import { onlineManager } from '@tanstack/react-query';
import { auxKey, listKey } from '@wrapt/api-client/query';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { mockReview, moveTarget } from '@/mocks/review';
import { inboxServer, required } from '@/test/inbox-app';
import { posts, proposal, renderReview, setupReviewTests } from './detail-test-support';
import { useDecision } from './useDecision';

setupReviewTests();
afterEach(() => {
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  vi.restoreAllMocks();
});
function Probe({ proposalKey = 'PC-1' }: { proposalKey?: string }) {
  const decision = useDecision(proposalKey);
  return (
    <>
      <button
        onClick={() => {
          void decision.run('approve', { edits: { title: 'Edited' }, note: 'Keep me' }, 1);
        }}
      >
        Send
      </button>
      <span>{decision.pending ? 'Sending' : 'Idle'}</span>
      {decision.failure && <p>{decision.failure.problem.kind}</p>}
    </>
  );
}

describe('useDecision @SHL-FR-62', () => {
  it.each([
    [412, 'version_conflict', 'This proposal changed while you were looking'],
    [409, 'conflict', 'Already decided'],
    [403, 'forbidden', "You can't make this decision"],
    [404, 'not_found', 'Proposal not found'],
  ])('maps HTTP %s %s and invalidates reads', async (status, code, title) => {
    const toast = vi.spyOn(notifications, 'notify');
    inboxServer.use(
      http.post('/api/v1/review/proposals/PC-1\\:approve', () =>
        HttpResponse.json({ code, status, title }, { status }),
      ),
    );
    const app = await renderReview(<Probe />);
    const key = auxKey('shell', 'proposal', { key: 'PC-1' });
    app.queryClient.setQueryData(key, structuredClone(proposal()));
    fireEvent.click(screen.getByText('Send'));
    await waitFor(() => {
      expect(toast).toHaveBeenCalledWith({ title });
    });
    expect(app.layer.generation.current()).toBe(0);
    expect(app.queryClient.getQueryState(key)?.isInvalidated).toBe(true);
  });

  it('allows one request at a time', async () => {
    mockReview.delayMs = 100;
    await renderReview(<Probe />);
    fireEvent.click(screen.getByText('Send'));
    fireEvent.click(screen.getByText('Send'));
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    await screen.findByText('Idle');
  });

  it('a network Retry reuses the exact request and cannot replay after a generation change', async () => {
    const toast = vi.spyOn(notifications, 'notify');
    const requests: { key: string | null; version: string | null; body: unknown }[] = [];
    inboxServer.use(
      http.post('/api/v1/review/proposals/PC-1\\:approve', async ({ request }) => {
        requests.push({
          key: request.headers.get('Idempotency-Key'),
          version: request.headers.get('If-Match'),
          body: await request.json(),
        });
        return HttpResponse.error();
      }),
    );
    const app = await renderReview(<Probe />);
    fireEvent.click(screen.getByText('Send'));
    await waitFor(() => {
      expect(toast).toHaveBeenCalled();
    });
    await screen.findByText('Idle');
    const retry = required(toast.mock.calls.at(-1)?.[0].action).onClick;
    act(retry);
    await waitFor(() => {
      expect(requests).toHaveLength(2);
    });
    expect(requests[1]).toEqual(requests[0]);
    await screen.findByText('Idle');
    app.layer.generation.advance();
    act(retry);
    await act(async () => {
      await Promise.resolve();
    });
    expect(requests).toHaveLength(2);
  });

  it.each(['generation', 'key', 'unmount'])(
    'ignores stale responses after %s changes @SHL-FR-63 @SHL-FR-66',
    async (cause) => {
      const toast = vi.spyOn(notifications, 'notify');
      moveTarget('T-1');
      const app = await renderReview(<Probe />);
      mockReview.delayMs = 100;
      fireEvent.click(screen.getByText('Send'));
      await waitFor(() => {
        expect(posts()).toHaveLength(1);
      });
      if (cause === 'generation') app.layer.generation.advance();
      if (cause === 'key') app.rerenderContent(<Probe proposalKey="PC-2" />);
      if (cause === 'unmount') app.unmount();
      await act(async () => {
        await delay(180);
      });
      expect(screen.queryByText('stale')).toBeNull();
      expect(toast).not.toHaveBeenCalled();
    },
  );

  it('invalidates detail, lists and Inbox without caching the mutation response', async () => {
    const toast = vi.spyOn(notifications, 'notify');
    const app = await renderReview(<Probe />);
    const keys = [
      auxKey('shell', 'proposal', { key: 'PC-1' }),
      listKey('shell', 'proposals', {}),
      auxKey('shell', 'inbox', { view: 'counts' }),
    ];
    const initial = structuredClone(proposal());
    for (const key of keys) app.queryClient.setQueryData(key, initial);
    fireEvent.click(screen.getByText('Send'));
    await waitFor(() => {
      expect(toast).toHaveBeenCalledWith({ title: 'Applied' });
    });
    for (const key of keys) {
      expect(app.queryClient.getQueryData(key)).toEqual(initial);
      expect(app.queryClient.getQueryState(key)?.isInvalidated).toBe(true);
    }
  });

  it('drops a successful response after an authorization change @SHL-FR-66', async () => {
    const toast = vi.spyOn(notifications, 'notify');
    const app = await renderReview(<Probe />);
    mockReview.delayMs = 100;
    fireEvent.click(screen.getByText('Send'));
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    app.layer.generation.advance();
    await screen.findByText('Idle');
    expect(proposal().state).toBe('applied');
    expect(toast).not.toHaveBeenCalled();
  });

  it.each(['offline', 'maintenance'])('checks the %s write guard before sending', async (mode) => {
    const toast = vi.spyOn(notifications, 'notify');
    await renderReview(<Probe />);
    if (mode === 'offline') onlineManager.setOnline(false);
    else
      maintenanceStore
        .getState()
        .setMaintenance({ read_only: true, message: 'A scheduled update' });
    fireEvent.click(screen.getByText('Send'));
    await waitFor(() => {
      expect(toast).toHaveBeenCalledWith({
        title: mode === 'offline' ? 'Offline' : 'Read-only maintenance: A scheduled update',
      });
    });
    expect(posts()).toHaveLength(0);
  });
});
