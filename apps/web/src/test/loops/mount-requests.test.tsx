import { screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { open, server, setupLoopsWorld } from './harness';

setupLoopsWorld();

describe('Loops mount requests (PF-30)', () => {
  it('asks for the loop list once, with its total, not once per consumer', async () => {
    const seen: string[] = [];
    const listener = ({ request }: { request: Request }) => {
      const url = new URL(request.url);
      if (request.method === 'GET') seen.push(`${url.pathname}${url.search}`);
    };
    server.events.on('request:start', listener);
    try {
      await open('/loops');
      await screen.findByRole('navigation', { name: 'Loops' });
      await new Promise((r) => setTimeout(r, 400));
    } finally {
      server.events.removeListener('request:start', listener);
    }
    const lists = seen.filter((r) => r.startsWith('/api/v1/loops?'));
    expect(lists).toHaveLength(1);
    expect(lists[0]).toContain('include_total=true');
  });
});
