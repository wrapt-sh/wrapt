import { act, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { mockLoops } from '@/mocks/loops';
import { commitChange, subIdsFor } from '@/mocks/realtime';
import { open, server, setupLoopsWorld, startLoopsRealtime } from './harness';

setupLoopsWorld();

/** The GET requests the mock server saw, by path. */
function watchGets(): () => string[] {
  const seen: string[] = [];
  const listener = ({ request }: { request: Request }) => {
    if (request.method === 'GET') seen.push(new URL(request.url).pathname);
  };
  server.events.on('request:start', listener);
  return () => seen;
}

const record = (key: string) => {
  const found = mockLoops.loops.get(key);
  if (!found) throw new Error(`no fixture ${key}`);
  return found;
};

describe('live run activity (C4, D4)', () => {
  it('a run event of a loop that is not open still refreshes the list', async () => {
    startLoopsRealtime();
    await open('/loops/L-1');
    await screen.findByRole('table', { name: 'Run history' });
    await waitFor(() => {
      expect(subIdsFor('collection:loop_runs').length).toBeGreaterThan(0);
    });
    const nav = await screen.findByRole('navigation', { name: 'Loops' });
    const row = await within(nav).findByRole('link', { name: /Enrich paying customers/ });
    expect(within(row).getByRole('img', { name: 'Last run: Done' })).toBeInTheDocument();

    // L-2's newest run fails. Only the run collection is told, as the real server does.
    const newest = record('L-2').runs.at(-1);
    if (!newest) throw new Error('no run');
    newest.status = 'failed';
    newest.error_class = 'executor_error';
    act(() => {
      commitChange(['collection:loop_runs'], {
        ref: `L-2/run-${String(newest.number)}`,
        event_type: 'loops.run.finished',
        op: 'updated',
        version: 1,
      });
    });
    await waitFor(() => {
      expect(within(row).getByRole('img', { name: 'Last run: Failed' })).toBeInTheDocument();
    });
  }, 20_000);

  it('a first load is not run activity: the loop is read once', async () => {
    const gets = watchGets();
    await open('/loops/L-2');
    await screen.findByRole('table', { name: 'Run history' });
    await new Promise((r) => setTimeout(r, 300));
    expect(gets().filter((p) => p === '/api/v1/loops/L-2')).toHaveLength(1);
    expect(gets().filter((p) => p === '/api/v1/loops/L-2/reviews')).toHaveLength(1);
  });

  it('a collection:loop_runs frame refetches the runs and, on a status change, the loop, the list and the reviews', async () => {
    startLoopsRealtime();
    const gets = watchGets();
    await open('/loops/L-2');
    const table = await screen.findByRole('table', { name: 'Run history' });
    await waitFor(() => {
      expect(subIdsFor('collection:loop_runs').length).toBeGreaterThan(0);
    });
    const nav = await screen.findByRole('navigation', { name: 'Loops' });
    const row = await within(nav).findByRole('link', { name: /Enrich paying customers/ });
    expect(within(row).getByRole('img', { name: 'Last run: Done' })).toBeInTheDocument();
    const before = (path: string) => gets().filter((p) => p === path).length;
    const reviews = before('/api/v1/loops/L-2/reviews');
    const loops = before('/api/v1/loops/L-2');
    const runsList = before('/api/v1/loops/L-2/runs');

    // The newest run fails. Only the run collection is told, as the real server does.
    const newest = record('L-2').runs.at(-1);
    if (!newest) throw new Error('no run');
    newest.status = 'failed';
    newest.error_class = 'executor_error';
    act(() => {
      commitChange(['collection:loop_runs'], {
        ref: `L-2/run-${String(newest.number)}`,
        event_type: 'loops.run.finished',
        op: 'updated',
        version: 1,
      });
    });

    expect(await within(table).findByText('Failed')).toBeInTheDocument();
    await waitFor(() => {
      expect(before('/api/v1/loops/L-2/runs')).toBeGreaterThan(runsList);
    });
    await waitFor(() => {
      expect(before('/api/v1/loops/L-2')).toBeGreaterThan(loops);
      expect(before('/api/v1/loops/L-2/reviews')).toBeGreaterThan(reviews);
    });
    // The stats follow (6 of 7 succeeded) and so does the list's last-run dot.
    const succeeded = await screen.findByRole('group', { name: 'Succeeded' });
    await waitFor(() => {
      expect(within(succeeded).getByTestId('stat-value')).toHaveTextContent('86%');
    });
    await waitFor(() => {
      expect(within(row).getByRole('img', { name: 'Last run: Failed' })).toBeInTheDocument();
    });
  });

  it('a new run appearing is run activity too', async () => {
    startLoopsRealtime();
    await open('/loops/L-2');
    await screen.findByRole('table', { name: 'Run history' });
    await waitFor(() => {
      expect(subIdsFor('collection:loop_runs').length).toBeGreaterThan(0);
    });
    const loop = record('L-2');
    const template = loop.runs.at(-1);
    if (!template) throw new Error('no run');
    const number = loop.nextRun;
    loop.nextRun += 1;
    loop.runs.push({
      ...structuredClone(template),
      id: `0198f0c0-9100-7000-8000-${String(number).padStart(12, '0')}`,
      number,
      status: 'running',
      summary: null,
      finished_at: null,
    });
    act(() => {
      commitChange(['collection:loop_runs'], {
        ref: `L-2/run-${String(number)}`,
        event_type: 'loops.run.started',
        op: 'created',
        version: 1,
      });
    });
    const runNow = await screen.findByRole('button', { name: 'Run now' });
    await waitFor(() => {
      expect(runNow).toBeDisabled();
    });
    expect(runNow).toHaveAttribute('title', 'A run of this loop is already in progress');
  });

  it('a collection:loops frame refetches the list', async () => {
    startLoopsRealtime();
    await open('/loops/L-2');
    const nav = await screen.findByRole('navigation', { name: 'Loops' });
    await within(nav).findByRole('link', { name: /Enrich paying customers/ });
    await waitFor(() => {
      expect(subIdsFor('collection:loops').length).toBeGreaterThan(0);
    });
    record('L-2').name = 'Enrich all customers';
    act(() => {
      commitChange(['collection:loops'], {
        ref: 'L-2',
        event_type: 'loops.loop.updated',
        op: 'updated',
        version: 99,
      });
    });
    expect(
      await within(nav).findByRole('link', { name: /Enrich all customers/ }),
    ).toBeInTheDocument();
  });
});
