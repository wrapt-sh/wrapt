import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockMeetings } from '@/mocks/meetings';
import { runAxe } from '../axe';
import { freezeClock, open, server, setupMeetingsWorld } from './harness';

setupMeetingsWorld();

const calls = () => screen.findByRole('region', { name: 'Calls' });
const titlesIn = (root: HTMLElement) =>
  within(root)
    .getAllByRole('link')
    .map((a) => a.querySelector('[data-slot="call-title"]')?.textContent);

describe('the Calls screen layout (CC2b G9.1, D22)', () => {
  it('is the mockup three-column grid, in place, with the mockup breakpoints', async () => {
    await open('/meetings');
    await calls();
    const grid = screen.getByTestId('meet-grid');
    const classes = grid.className;
    expect(classes).toContain('min-[1241px]:grid-cols-[340px_minmax(0,1fr)_300px]');
    expect(classes).toContain('min-[1041px]:grid-cols-[340px_minmax(0,1fr)_260px]');
    expect(classes).toContain('min-[861px]:grid-cols-[300px_minmax(0,1fr)_240px]');
    expect(within(grid).getByRole('region', { name: 'Calls' })).toBeVisible();
    expect(
      await within(grid).findByRole('complementary', { name: 'Meeting details' }),
    ).toBeVisible();
    // Never a drawer.
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('/meetings opens the most recent recorded meeting in the detail', async () => {
    freezeClock();
    await open('/meetings');
    expect(await screen.findByRole('heading', { level: 2, name: 'Weekly planning' })).toBeVisible();
    const list = await calls();
    expect(within(list).getByRole('link', { name: /Weekly planning/ })).toHaveAttribute(
      'aria-current',
      'page',
    );
  });

  it('clicking a row opens /meetings/$key and keeps the list search and chip', async () => {
    const { router } = await open('/meetings?filter=zoom');
    const list = await calls();
    await userEvent.click(await within(list).findByRole('link', { name: /Larkspur Bank/ }));
    expect(await screen.findByRole('heading', { level: 2, name: /Larkspur Bank/ })).toBeVisible();
    expect(router.state.location.pathname).toBe('/meetings/M-46');
    expect(router.state.location.search).toMatchObject({ filter: 'zoom' });
    // The list is still filtered to Zoom calls.
    expect(within(await calls()).queryByRole('link', { name: /Growth sync/ })).toBeNull();
  });
});

describe('the Calls list (CC2b G9.2, D23)', () => {
  it('groups the calls into Today, This week and Earlier, newest first', async () => {
    freezeClock();
    await open('/meetings');
    const list = await calls();
    await within(list).findByRole('link', { name: /Weekly planning/ });
    const groups = within(list)
      .getAllByRole('group')
      .filter((g) => g.getAttribute('aria-label') !== 'Filter calls');
    expect(groups.map((g) => g.getAttribute('aria-label'))).toEqual([
      'Today',
      'This week',
      'Earlier',
    ]);
    expect(titlesIn(groups[0] as HTMLElement)).toEqual(['Weekly planning', 'Support triage']);
    expect(titlesIn(groups[1] as HTMLElement)).toEqual([
      'Larkspur Bank: security review',
      'Maya and Tom: 1:1',
      'Vendor negotiation prep',
    ]);
    expect(titlesIn(groups[2] as HTMLElement)).toEqual([
      'Growth sync',
      'Northwind: pilot week 3 check-in',
      'Company all-hands',
    ]);
  });

  it('does not list upcoming meetings', async () => {
    await open('/meetings');
    const list = await calls();
    await within(list).findByRole('link', { name: /Growth sync/ });
    expect(within(list).queryAllByRole('link').length).toBe(8);
  });

  it('a row says when, how long, where and with whom', async () => {
    freezeClock();
    await open('/meetings');
    const row = await within(await calls()).findByRole('link', { name: /Growth sync/ });
    expect(row).toHaveTextContent(/Oct 20 \d\d:\d\d/);
    expect(row).toHaveTextContent('42 min');
    expect(row).toHaveTextContent('Google Meet');
    expect(row.querySelectorAll('[data-avatar]').length).toBe(4);
  });

  it('shows outside people as the quiet avatar variant', async () => {
    freezeClock();
    await open('/meetings');
    const row = await within(await calls()).findByRole('link', { name: /Larkspur Bank/ });
    expect(row.querySelectorAll('[data-external] [data-avatar]').length).toBe(1);
    expect(row.querySelectorAll('[data-avatar]').length).toBe(3);
  });

  it('marks a private meeting with a lock and a skipped one with a reason pill', async () => {
    freezeClock();
    await open('/meetings');
    const list = await calls();
    const priv = await within(list).findByRole('link', { name: /Maya and Tom/ });
    expect(within(priv).getByRole('img', { name: 'Private meeting' })).toBeVisible();
    const skipped = within(list).getByRole('link', { name: /Vendor negotiation prep/ });
    const pill = within(skipped).getByText('Not imported');
    expect(pill).toHaveAttribute('title', 'Skipped by a participant');
    expect(within(skipped).queryByRole('img', { name: 'Private meeting' })).toBeNull();
  });

  it('the chips All, Customer, Internal, Zoom and Google Meet filter the list', async () => {
    await open('/meetings');
    const list = await calls();
    await within(list).findByRole('link', { name: /Growth sync/ });
    const chips = within(within(list).getByRole('group', { name: 'Filter calls' }));
    expect(chips.getAllByRole('button').map((b) => b.textContent)).toEqual([
      'All',
      'Customer',
      'Internal',
      'Zoom',
      'Google Meet',
      'Filters',
    ]);
    expect(chips.getByRole('button', { name: 'All' })).toHaveAttribute('aria-pressed', 'true');

    await userEvent.click(chips.getByRole('button', { name: 'Customer' }));
    await waitFor(() => {
      expect(titlesIn(list).sort()).toEqual([
        'Larkspur Bank: security review',
        'Northwind: pilot week 3 check-in',
        'Vendor negotiation prep',
      ]);
    });
    expect(chips.getByRole('button', { name: 'Customer' })).toHaveAttribute('aria-pressed', 'true');

    await userEvent.click(chips.getByRole('button', { name: 'Zoom' }));
    await waitFor(() => {
      expect(titlesIn(list).sort()).toEqual([
        'Larkspur Bank: security review',
        'Northwind: pilot week 3 check-in',
        'Support triage',
      ]);
    });

    await userEvent.click(chips.getByRole('button', { name: 'Google Meet' }));
    await waitFor(() => {
      expect(titlesIn(list)).toContain('Growth sync');
      expect(titlesIn(list)).not.toContain('Support triage');
    });

    await userEvent.click(chips.getByRole('button', { name: 'Internal' }));
    await waitFor(() => {
      expect(titlesIn(list)).not.toContain('Larkspur Bank: security review');
    });
    await userEvent.click(chips.getByRole('button', { name: 'All' }));
    await waitFor(() => {
      expect(titlesIn(list)).toContain('Larkspur Bank: security review');
    });
  });

  it(
    'a transcript hit shows its time and line and opens the transcript at that moment',
    { timeout: 15000 },
    async () => {
      const { router } = await open('/meetings');
      const list = await calls();
      await within(list).findByRole('link', { name: /Growth sync/ });
      await userEvent.type(
        within(list).getByRole('searchbox', { name: 'Search meetings' }),
        'pricing test',
      );
      await waitFor(() => {
        expect(titlesIn(list)).toEqual(['Growth sync', 'Company all-hands']);
      });
      const row = within(list).getByRole('link', { name: /Growth sync/ });
      expect(row).toHaveTextContent('00:12');
      expect(row).toHaveTextContent('Morning. Three things today: the pricing test');
      const marks = [...row.querySelectorAll('mark')].map((m) => m.textContent.toLowerCase());
      expect(marks).toContain('pricing');
      expect(marks).toContain('test');
      const href = new URL(row.getAttribute('href') ?? '', 'http://x.example');
      expect(href.pathname).toBe('/meetings/M-41');
      expect(href.searchParams.get('tab')).toBe('transcript');
      expect(href.searchParams.get('t')).toBe('12');
      expect(href.searchParams.get('q')).toBe('pricing test');
      await userEvent.click(row);
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/meetings/M-41');
      });
      expect(router.state.location.search).toMatchObject({ tab: 'transcript', t: 12 });
    },
  );

  it(
    'shows a search match that is not on any loaded list page, with its line',
    { timeout: 15000 },
    async () => {
      server.use(
        http.get('/api/v1/meetings', () => {
          const row = mockMeetings.records.get('M-48')?.detail;
          return HttpResponse.json({ items: row ? [row] : [], next_cursor: null });
        }),
      );
      await open('/meetings?q=pricing%20test');
      const list = await calls();
      const row = await within(list).findByRole('link', { name: /Growth sync/ });
      expect(row).toHaveTextContent('Morning. Three things today: the pricing test');
      expect(titlesIn(list)).not.toContain('Weekly planning');
    },
  );

  it.each([
    ['language', 'language=en'],
    ['open action items', 'open=true'],
  ])(
    'keeps a search hit out when the server filtered it out by %s',
    { timeout: 15000 },
    async (_name, query) => {
      server.use(
        http.get('/api/v1/meetings', () => HttpResponse.json({ items: [], next_cursor: null })),
      );
      await open(`/meetings?q=pricing%20test&${query}`);
      const list = await calls();
      expect(await within(list).findByText('No meeting mentions “pricing test”.')).toBeVisible();
      expect(within(list).queryByRole('link', { name: /Growth sync/ })).toBeNull();
    },
  );

  it('shows a hit the server filter kept, even on a later page', { timeout: 15000 }, async () => {
    server.use(
      http.get('/api/v1/meetings', ({ request }) => {
        const row = [...mockMeetings.records.values()].find((r) =>
          r.detail.title.startsWith('Growth sync'),
        )?.detail;
        const other = mockMeetings.records.get('M-40')?.detail;
        const cursor = new URL(request.url).searchParams.get('cursor');
        return HttpResponse.json(
          cursor === null
            ? { items: other ? [other] : [], next_cursor: 'p2' }
            : { items: row ? [row] : [], next_cursor: null },
        );
      }),
    );
    await open('/meetings?q=pricing%20test&language=en');
    const list = await calls();
    expect(await within(list).findByRole('link', { name: /Growth sync/ })).toBeVisible();
  });

  it('searches titles too, and says so when nothing is found', async () => {
    await open('/meetings?q=larkspur');
    const list = await calls();
    expect(await within(list).findByRole('link', { name: /Larkspur Bank/ })).toBeVisible();
    expect(within(list).getAllByRole('link').length).toBe(1);

    const box = within(list).getByRole('searchbox', { name: 'Search meetings' });
    await userEvent.clear(box);
    await userEvent.type(box, 'zzzz');
    expect(await within(list).findByText('No meeting mentions “zzzz”.')).toBeVisible();
  });

  it('shows the next page on request', async () => {
    const seen: (string | null)[] = [];
    server.use(
      http.get('/api/v1/meetings', ({ request }) => {
        const cursor = new URL(request.url).searchParams.get('cursor');
        seen.push(cursor);
        const rows = [...mockMeetings.records.values()]
          .filter((r) => r.detail.import.status !== 'scheduled')
          .sort((a, b) => (b.detail.started_at ?? '').localeCompare(a.detail.started_at ?? ''))
          .map((r) => r.detail);
        return HttpResponse.json({
          items: cursor === null ? rows.slice(0, 2) : rows.slice(2),
          next_cursor: cursor === null ? 'page-2' : null,
        });
      }),
    );
    await open('/meetings');
    const list = await calls();
    await within(list).findByRole('link', { name: /Weekly planning/ });
    expect(within(list).getAllByRole('link').length).toBe(2);
    await userEvent.click(within(list).getByRole('button', { name: 'Show more' }));
    await within(list).findByRole('link', { name: /Growth sync/ });
    expect(within(list).getAllByRole('link').length).toBe(8);
    expect(within(list).queryByRole('button', { name: 'Show more' })).toBeNull();
    expect(seen).toContain('page-2');
  });

  it('has no serious accessibility violations', async () => {
    const { container } = await open('/meetings');
    await within(await calls()).findByRole('link', { name: /Growth sync/ });
    await screen.findByRole('heading', { level: 2 });
    expect(await runAxe(container)).toEqual([]);
  });
});
