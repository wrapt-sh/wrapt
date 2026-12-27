import { act, screen, waitFor, within } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import type { PoolSummary } from '@wrapt/api-client/platform';
import { commitChange } from '@/mocks/realtime';
import { mockThreads } from '@/mocks/threads';
import { open, server, setupThreadsWorld, startRealtime } from '../threads/harness';

/*
 * What Threads puts into the shell (AG6b C3, D10): only the "agents running" dot in the nav item.
 * The pool status item and the Sessions / Account pool tabs are gone.
 */
setupThreadsWorld();

const summary = (patch: Partial<PoolSummary> = {}): PoolSummary => ({
  busy: 3,
  total: 6,
  free: 2,
  cooling: 1,
  unit: 'accounts',
  ...patch,
});

const useSummary = (body: PoolSummary | 'error') => {
  server.use(
    http.get('/api/v1/threads/pool/summary', () =>
      body === 'error'
        ? HttpResponse.json({ type: 'about:blank', title: 'Down', status: 500 }, { status: 500 })
        : HttpResponse.json(body),
    ),
  );
};

const banner = () => within(screen.getByRole('banner'));

describe('what Threads no longer puts into the module rail (D10)', () => {
  it('has no pool status item in the module rail', async () => {
    useSummary(summary());
    await open('/threads/pool');
    await screen.findByRole('navigation', { name: 'Modules' });
    await new Promise((r) => setTimeout(r, 50));
    expect(document.querySelector('[data-rail="status"]')).toBeNull();
    expect(banner().queryByTitle('Shared agent accounts')).toBeNull();
    expect(banner().queryByRole('link', { name: /accounts busy/ })).toBeNull();
  });

  it('has no Sessions / Account pool tabs', async () => {
    useSummary(summary());
    await open('/threads');
    await screen.findByRole('navigation', { name: 'Modules' });
    expect(screen.queryByRole('navigation', { name: 'Threads sections' })).toBeNull();
  });
});

describe('the "agents running" dot', () => {
  const dot = () =>
    within(screen.getByRole('navigation', { name: 'Modules' })).queryByTitle(
      'Agent threads running',
    );

  it('shows while a thread runs and follows collection:threads changes', async () => {
    useSummary(summary());
    await open('/threads/pool');
    startRealtime();
    const nav = await screen.findByRole('navigation', { name: 'Modules' });
    const link = within(nav).getByRole('link', { name: /^Threads/ });
    await waitFor(() => {
      expect(dot()).not.toBeNull();
    });
    expect(link).toContainElement(dot());
    expect(within(link).getByRole('img', { name: 'Agent threads running' })).toBeInTheDocument();

    // Every open thread goes quiet.
    for (const rec of mockThreads.threads.values()) {
      if (['running', 'provisioning', 'resuming'].includes(rec.thread.status)) {
        rec.thread.status = 'idle';
        rec.thread.version += 1;
      }
    }
    act(() => {
      commitChange(['collection:threads'], {
        ref: 'TH-9',
        event_type: 'threads.thread.updated',
        op: 'updated',
      });
    });
    await waitFor(() => {
      expect(dot()).toBeNull();
    });

    // One starts again.
    const first = [...mockThreads.threads.values()].find((r) => r.thread.status === 'idle');
    if (!first) throw new Error('an idle thread');
    first.thread.status = 'running';
    first.thread.version += 1;
    act(() => {
      commitChange(['collection:threads'], {
        ref: first.thread.key,
        event_type: 'threads.thread.updated',
        op: 'updated',
      });
    });
    await waitFor(() => {
      expect(dot()).not.toBeNull();
    });
  });
});
