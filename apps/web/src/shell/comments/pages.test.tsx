import { act, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { mockComments, seedMockComments } from '@/mocks/comments';
import { useCommentPages } from './pages';
import { commentReads, maxConcurrentReads, mountComments, setupCommentTests } from './test-helpers';

// The 2,200-comment fixtures load eleven pages through the scheduler; on a loaded runner that
// exceeds Vitest's default 5 s per test (the assertions keep their own, shorter waits).
vi.setConfig({ testTimeout: 20_000 });
setupCommentTests();

function Probe({ subject = 'T-1' }: { subject?: string }) {
  const pages = useCommentPages(subject);
  return (
    <>
      <output aria-label="Row count">{pages.rows.length}</output>
      {pages.error ? (
        <p role="alert">Failed</p>
      ) : (
        <div>
          {pages.rows
            .filter(
              (c, index) =>
                index < 3 ||
                index >= pages.rows.length - 3 ||
                ['Task comment 200', 'Task comment 401', 'Old edit', 'Comment deleted'].includes(
                  c.body_md,
                ),
            )
            .map((c) => (
              <span key={c.id}>{c.body_md || 'Comment deleted'}</span>
            ))}
        </div>
      )}
      {pages.loadingMore && <p>Loading more comments…</p>}
    </>
  );
}

describe('comment pages @SHL-FR-30 @SHL-FR-32', () => {
  it('chains all 11 pages without a cap and releases every observed query on unmount', async () => {
    seedMockComments('T-1', 2200);
    const { unmount, queryClient } = await mountComments(<Probe />, { retryNetwork: true });
    await waitFor(() => expect(screen.getByLabelText('Row count')).toHaveTextContent('2200'), {
      timeout: 10000,
    });
    expect(commentReads()).toHaveLength(11);
    expect(commentReads().every((r) => r.query.get('limit') === '200')).toBe(true);
    unmount();
    await waitFor(() => {
      expect(
        queryClient.getQueryCache().findAll({ predicate: (q) => q.queryKey[2] === 'comments' }),
      ).toHaveLength(0);
    });
  });

  it.each(['activity', 'resync graph_changed', 'reconnection', 'coverage', 'fallback polling'])(
    'bounds a %s sweep, requests the tail first and history newest first',
    async (trigger) => {
      const rows = seedMockComments('T-1', 2199);
      const app = await mountComments(<Probe />, { realtime: true, retryNetwork: true });
      await screen.findByText('Task comment 2199', {}, { timeout: 10000 });
      await waitFor(() => {
        expect(app.queryClient.isFetching()).toBe(0);
      });
      const cursors = [...new Set(commentReads().map((r) => r.query.get('cursor')))];
      mockComments.requests = [];
      const tail = cursors.at(-1);
      mockComments.delayMs = (query) => (query.get('cursor') === tail ? 10 : 60);
      const newest = rows.at(-1);
      if (!newest) throw new Error('fixture');
      const added = {
        ...newest,
        id: 'remote-new',
        body_md: 'Remote newest',
        created_at: '2026-10-24T10:00:00Z',
      };
      mockComments.items.get('T-1')?.set(added.id, added);
      act(() => {
        if (trigger === 'activity')
          app.socket.emit({
            t: 'notify',
            sub: app.socket.subId('activity:T-1') ?? '',
            kind: 'comments.comment.created',
            ref: 'T-1',
            id: added.id,
          });
        else if (trigger === 'resync graph_changed')
          app.socket.emit({ t: 'resync', reason: 'graph_changed' });
        else if (trigger === 'reconnection') app.socket.close(1006);
        else
          void app.layer.readEpochs.invalidate({ predicate: (q) => q.queryKey[2] === 'comments' });
      });
      await screen.findByText('Remote newest', {}, { timeout: 5000 });
      expect(commentReads()[0]?.query.get('cursor')).toBe(tail);
      expect(commentReads().filter((r) => r.query.get('cursor') === tail)).toHaveLength(1);
      await waitFor(
        () => {
          expect(commentReads().filter((r) => r.endedAt !== undefined)).toHaveLength(11);
        },
        { timeout: 10000 },
      );
      expect(
        commentReads()
          .slice(1)
          .map((r) => r.query.get('cursor')),
      ).toEqual(cursors.slice(0, -1).reverse());
      expect(maxConcurrentReads()).toBeLessThanOrEqual(2);
    },
  );

  it('shows successive tail notices and promotes edits and deletes on page 1 past slow history', async () => {
    const rows = seedMockComments('T-1', 2198),
      first = rows[0],
      last = rows.at(-1);
    if (!first || !last) throw new Error('fixture');
    const app = await mountComments(<Probe />, { realtime: true, retryNetwork: true });
    await screen.findByText('Task comment 2198', {}, { timeout: 10000 });
    await waitFor(() => {
      expect(app.queryClient.isFetching()).toBe(0);
    });
    const tail = commentReads().at(-1)?.query.get('cursor');
    const notify = (kind: string, id: string) => {
      act(() => {
        app.socket.emit({
          t: 'notify',
          sub: app.socket.subId('activity:T-1') ?? '',
          kind,
          ref: 'T-1',
          id,
        });
      });
    };
    mockComments.requests = [];
    mockComments.delayMs = (q) => (q.get('cursor') && q.get('cursor') !== tail ? 2000 : 10);
    for (const n of [1, 2]) {
      const added = {
        ...last,
        id: `new-${String(n)}`,
        body_md: `Remote ${String(n)}`,
        created_at: `2026-10-24T11:00:0${String(n)}Z`,
      };
      mockComments.items.get('T-1')?.set(added.id, added);
      notify('comments.comment.created', added.id);
      await screen.findByText(added.body_md, {}, { timeout: 15_000 });
      expect(maxConcurrentReads()).toBeLessThanOrEqual(2);
    }
    for (const verb of ['edited', 'deleted']) {
      mockComments.requests = [];
      mockComments.items.get('T-1')?.set(first.id, {
        ...first,
        body_md: verb === 'edited' ? 'Old edit' : '',
        deleted_at: verb === 'deleted' ? '2026-10-24T12:00:00Z' : null,
      });
      notify(`comments.comment.${verb}`, first.id);
      await screen.findByText(
        verb === 'edited' ? 'Old edit' : 'Comment deleted',
        {},
        { timeout: 15_000 },
      );
      expect(commentReads().findIndex((r) => !r.query.has('cursor'))).toBeLessThan(2);
    }
  });

  it('re-keys following pages after a cursor changes and deduplicates rows', async () => {
    const rows = seedMockComments('T-1', 401),
      first = rows[0];
    if (!first) throw new Error('fixture');
    const app = await mountComments(<Probe />, { retryNetwork: true });
    await screen.findByText('Task comment 401');
    const original = commentReads()[1]?.query.get('cursor');
    mockComments.items
      .get('T-1')
      ?.set('late', { ...first, id: 'late', body_md: 'Late commit', created_at: first.created_at });
    await act(() =>
      app.layer.readEpochs.invalidate({ predicate: (q) => q.queryKey[2] === 'comments' }),
    );
    await waitFor(() => expect(screen.getByLabelText('Row count')).toHaveTextContent('402'));
    expect(screen.getAllByText('Task comment 200')).toHaveLength(1);
    expect(
      commentReads().some((r) => r.query.has('cursor') && r.query.get('cursor') !== original),
    ).toBe(true);
  });

  it('discovers a new last page when the old tail overflows', async () => {
    const rows = seedMockComments('T-1', 200),
      last = rows.at(-1);
    if (!last) throw new Error('fixture');
    const app = await mountComments(<Probe />, { retryNetwork: true });
    await screen.findByText('Task comment 200');
    mockComments.items.get('T-1')?.set('overflow', {
      ...last,
      id: 'overflow',
      body_md: 'Overflow',
      created_at: '2026-10-24T12:00:00Z',
    });
    await act(() =>
      app.layer.readEpochs.invalidate({ predicate: (q) => q.queryKey[2] === 'comments' }),
    );
    await screen.findByText('Overflow');
    expect(screen.getByLabelText('Row count')).toHaveTextContent('201');
  });

  it.each(['activity', 'resync', 'reconnection'])(
    'shows a remote tail after one fast request with 2 s history reads during %s',
    async (trigger) => {
      const rows = seedMockComments('T-1', 2199),
        last = rows.at(-1);
      if (!last) throw new Error('fixture');
      const app = await mountComments(<Probe />, { realtime: true, retryNetwork: true });
      await screen.findByText('Task comment 2199', {}, { timeout: 10000 });
      await waitFor(() => {
        expect(app.queryClient.isFetching()).toBe(0);
      });
      const tail = commentReads().at(-1)?.query.get('cursor');
      mockComments.requests = [];
      mockComments.delayMs = (q) => (q.get('cursor') === tail ? 10 : 2000);
      mockComments.items.get('T-1')?.set('remote', {
        ...last,
        id: 'remote',
        body_md: 'Fast remote comment',
        created_at: '2026-10-24T12:00:00Z',
      });
      act(() => {
        if (trigger === 'activity')
          app.socket.emit({
            t: 'notify',
            sub: app.socket.subId('activity:T-1') ?? '',
            kind: 'comments.comment.created',
            ref: 'T-1',
            id: 'remote',
          });
        else if (trigger === 'resync') app.socket.emit({ t: 'resync', reason: 'graph_changed' });
        else app.socket.close(1006);
      });
      await screen.findByText('Fast remote comment');
      expect(commentReads().filter((r) => r.query.get('cursor') === tail)).toHaveLength(1);
      expect(commentReads()).toHaveLength(2);
      expect(commentReads()[1]?.endedAt).toBeUndefined();
      expect(maxConcurrentReads()).toBeLessThanOrEqual(2);
      app.unmount();
    },
  );

  it('aborts queued history on unmount, so it never reaches the transport', async () => {
    seedMockComments('T-1', 2200);
    const app = await mountComments(<Probe />, { retryNetwork: true });
    await screen.findByText('Task comment 2200', {}, { timeout: 10000 });
    mockComments.requests = [];
    mockComments.delayMs = 2000;
    void app.layer.readEpochs.invalidate({
      predicate: (query) => query.queryKey[2] === 'comments',
    });
    await waitFor(() => {
      expect(commentReads()).toHaveLength(2);
    });
    app.unmount();
    await new Promise((resolve) => setTimeout(resolve, 40));
    expect(commentReads()).toHaveLength(2);
    expect(commentReads().every((request) => request.endedAt !== undefined)).toBe(true);
    expect(app.queryClient.isFetching()).toBe(0);
  });
});
