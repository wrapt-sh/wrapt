import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { open, server, setupCrmWorld } from './harness';

setupCrmWorld();

/** Path plus query of every request made while `run` is going. */
async function requestsDuring(run: () => Promise<void>): Promise<string[]> {
  const seen: string[] = [];
  const onStart = ({ request }: { request: Request }) => {
    const url = new URL(request.url);
    seen.push(`${url.pathname}${url.search}`);
  };
  server.events.on('request:start', onStart);
  try {
    await run();
    await new Promise((r) => setTimeout(r, 300));
  } finally {
    server.events.removeListener('request:start', onStart);
  }
  return seen;
}

describe('the CRM layout requests (PF-20)', () => {
  it.each(['/crm/people', '/crm/companies', '/crm/signals'])(
    'on %s it loads no 200-company page and the board once',
    async (url) => {
      const seen = await requestsDuring(async () => {
        await open(url);
        await screen.findByRole('combobox', { name: 'Owner' });
      });
      expect(seen.filter((r) => /\/crm\/pipelines\/[^/]+\/board/.test(r))).toHaveLength(1);
      expect(seen.filter((r) => /\/companies\?.*limit=200/.test(r))).toEqual([]);
    },
  );

  it('lists the directory people in the Owner select', async () => {
    await open('/crm/people');
    await userEvent.click(await screen.findByRole('combobox', { name: 'Owner' }));
    expect(await screen.findByRole('option', { name: 'Maya Lind' })).toBeInTheDocument();
  });
});
