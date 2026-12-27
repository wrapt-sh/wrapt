import { act, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { commitChange } from '@/mocks/realtime';
import { open, server, setupThreadsWorld, startRealtime } from '../threads/harness';

/*
 * PF-07: on a screen that is not Threads, the shell frame (the nav dot and Home's thread count)
 * reads only `GET /threads/counts`. It never loads the 200-row list, and one `change` frame on
 * `collection:threads` costs at most one request.
 */
setupThreadsWorld();

const threadRequests = (urls: string[]): string[] =>
  urls
    .map((raw) => new URL(raw))
    .filter((url) => url.pathname.startsWith('/api/v1/threads'))
    .map((url) => `${url.pathname}${url.search}`);

function record(): { urls: string[]; stop: () => void } {
  const urls: string[] = [];
  const listener = ({ request }: { request: Request }) => {
    urls.push(request.url);
  };
  server.events.on('request:start', listener);
  return {
    urls,
    stop: () => {
      server.events.removeListener('request:start', listener);
    },
  };
}

describe('the shell frame on a non-threads route', () => {
  it('never requests the 200-row thread list, and a change frame costs one counts request', async () => {
    const seen = record();
    try {
      await open('/settings');
      startRealtime();
      const nav = await screen.findByRole('navigation', { name: 'Modules' });
      await waitFor(() => {
        expect(within(nav).getByRole('img', { name: 'Agent threads running' })).toBeInTheDocument();
      });
      // Let the first round of mount requests settle.
      await new Promise((r) => setTimeout(r, 400));
      const mount = threadRequests(seen.urls);
      expect(mount.some((u) => u.includes('limit=200'))).toBe(false);
      expect(mount.filter((u) => u.startsWith('/api/v1/threads?'))).toEqual([]);
      expect(mount).toContain('/api/v1/threads/counts');

      const before = seen.urls.length;
      act(() => {
        commitChange(['collection:threads'], {
          ref: 'TH-9',
          event_type: 'threads.thread.updated',
          op: 'updated',
        });
      });
      // The list debounce is 250 ms; wait past it.
      await new Promise((r) => setTimeout(r, 800));
      const after = threadRequests(seen.urls.slice(before));
      expect(after.some((u) => u.includes('limit=200'))).toBe(false);
      expect(after.filter((u) => u.startsWith('/api/v1/threads?'))).toEqual([]);
      expect(after.filter((u) => u === '/api/v1/threads/counts').length).toBeLessThanOrEqual(1);
      expect(after.length).toBeLessThanOrEqual(1);
    } finally {
      seen.stop();
    }
  });
});
