import { entityKey, listRows, replaceRow, rowRef } from '@wrapt/api-client/query';
import { QueryObserver } from '@tanstack/react-query';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { generateKeyBetween } from 'fractional-indexing';
import { http, passthrough } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { emitFrame, subIdsFor, wsHandlers } from '@/mocks/realtime';
import { deferred } from '@/test/data-layer';
import {
  handlers,
  mockTasks,
  openTasks,
  seedTaskRows,
  startTasksRealtime,
  stopTasksWorld,
  tasksWorld,
} from '@/test/tasks-app';

const server = setupServer(...handlers, ...wsHandlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  server.resetHandlers();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});

describe('Revoked task snapshots (B1)', { timeout: 20_000 }, () => {
  it.each([
    ['board', false, 'forbidden'],
    ['list', false, 'acl_changed'],
    ['board', true, 'forbidden'],
  ] as const)(
    'drops T-1 from the %s (expanded chain: %s) before the %s refetch answers',
    async (view, expanded, reason) => {
      const count = expanded ? 125 : 2;
      seedTaskRows(count);
      if (expanded) {
        const first = mockTasks.items.get('T-1');
        const last = mockTasks.items.get(`T-${String(count)}`);
        if (!first || !last) throw new Error('Missing chain fixtures');
        // Revoke a row found only on the continuation page, beyond the retained first page.
        first.rank = generateKeyBetween(last.rank, null);
      }
      startTasksRealtime();
      await openTasks(`/tasks?view=${view}&order=manual`, client);
      const results = await screen.findByRole('region', {
        name: view === 'board' ? 'To do' : 'Task list',
      });
      if (expanded) {
        await userEvent.setup().click(within(results).getByRole('button', { name: 'Load more' }));
        await waitFor(() => {
          expect(results.querySelectorAll('[data-task-key]')).toHaveLength(count);
        });
      }
      expect(within(results).getByText('T-1')).toBeInTheDocument();
      expect(within(results).getByText('Task 1')).toBeInTheDocument();

      // An observed entity gives the real socket bridge an entity-scoped revocation target.
      const observer = new QueryObserver(client, {
        queryKey: entityKey('tasks', 'T-1'),
        initialData: mockTasks.items.get('T-1'),
        enabled: false,
      });
      const unsubscribe = observer.subscribe(() => undefined);
      const answer = deferred<undefined>();
      const started = deferred<undefined>();
      let answered = false;
      let refetch: Promise<void> | undefined;
      try {
        await waitFor(() => {
          expect(subIdsFor('entity:T-1')).toHaveLength(1);
        });
        server.use(
          http.post('/api/v1/tasks\\:query', async () => {
            started.resolve(undefined);
            await answer.promise;
            answered = true;
            return passthrough();
          }),
        );
        mockTasks.items.delete('T-1');
        const [sub] = subIdsFor('entity:T-1');
        act(() => {
          emitFrame(
            reason === 'forbidden'
              ? { t: 'error', code: 'forbidden', sub }
              : { t: 'resync', reason: 'acl_changed', subs: [sub] },
          );
        });
        const lists = { queryKey: ['tasks', 'list', 'tasks'] };
        await waitFor(() => {
          const rows = client.getQueriesData(lists).flatMap(([, data]) => listRows(data));
          expect(rows.some((row) => rowRef(row) === 'T-1')).toBe(false);
          expect(rows.some((row) => rowRef(row) === 'T-2')).toBe(true);
        });
        act(() => {
          refetch = client.invalidateQueries(lists);
        });
        await started.promise;
        await waitFor(() => {
          expect(within(results).queryByText('T-1')).toBeNull();
          expect(within(results).queryByText('Task 1')).toBeNull();
        });
        expect(within(results).getByText('T-2')).toBeInTheDocument();
        expect(
          within(results).getByRole('heading', { name: `To do ${String(count - 1)}` }),
        ).toBeInTheDocument();
        expect(answered).toBe(false);

        // A later cache render must neither resurrect the snapshot nor lose the count adjustment.
        act(() => {
          client.setQueriesData(lists, (data: unknown) =>
            replaceRow(data, 'T-2', (row: Record<string, unknown>) => ({
              ...row,
              title: 'Still available',
            })),
          );
        });
        await within(results).findByText('Still available');
        expect(within(results).queryByText('T-1')).toBeNull();
        expect(within(results).queryByText('Task 1')).toBeNull();
        expect(
          within(results).getByRole('heading', { name: `To do ${String(count - 1)}` }),
        ).toBeInTheDocument();
        expect(answered).toBe(false);
      } finally {
        unsubscribe();
        answer.resolve(undefined);
        await act(async () => {
          await refetch;
        });
      }
    },
  );
});
