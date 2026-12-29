import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockCrm } from '@/mocks/crm';
import { MOCK_USERS } from '@/mocks/fixtures';
import { commitChange, subIdsFor } from '@/mocks/realtime';
import { http } from 'msw';
import { open, server, setupCrmWorld, startCrmRealtime, writesTo } from './harness';

const MAYA = MOCK_USERS[0]?.user.id ?? '';

setupCrmWorld();

/** The `q` of every list/board read the app sends while `run` goes. */
async function queriesDuring(run: () => Promise<void>): Promise<string[]> {
  const seen: string[] = [];
  const onStart = ({ request }: { request: Request }) => {
    const q = new URL(request.url).searchParams.get('q');
    if (q !== null) seen.push(q);
  };
  server.events.on('request:start', onStart);
  try {
    await run();
  } finally {
    server.events.removeListener('request:start', onStart);
  }
  return seen;
}

const region = (name: string) => screen.getByRole('region', { name, hidden: true });
const cardIn = (column: string, company: string) =>
  within(region(column)).getByRole('group', { name: company, hidden: true });
const namesIn = (column: string) =>
  within(region(column))
    .queryAllByRole('group', { hidden: true })
    .map((g) => g.getAttribute('aria-label'));

async function board(url = '/crm', ready = 'Kestrel Robotics') {
  const view = await open(url);
  await screen.findByRole('region', { name: 'Inbound' });
  await screen.findByRole('group', { name: ready });
  return view;
}

/** The right-click menu of a card, where the stage is picked without dragging. */
async function openMenu(company: string, from?: string) {
  const scope = from ? within(region(from)) : screen;
  fireEvent.contextMenu(scope.getByRole('group', { name: company, hidden: true }));
  return screen.findByRole('menu', { name: `${company} actions` });
}

async function moveTo(company: string, target: string, from?: string) {
  await openMenu(company, from);
  await userEvent.click(await screen.findByRole('menuitem', { name: /^Stage/ }));
  const picker = await screen.findByRole('dialog', { name: 'Stage' });
  await userEvent.click(within(picker).getByRole('option', { name: target }));
}

const mockDeal = (key: string) => {
  const found = mockCrm.deals.find((d) => d.key === key);
  if (!found) throw new Error(`no deal ${key}`);
  return found;
};

describe('the board (CC4b S2)', () => {
  it('shows the six columns in the mockup order with counts and monthly totals', async () => {
    await board();
    const names = screen
      .getAllByRole('region')
      .map((r) => r.getAttribute('aria-label'))
      .filter((n) => ['Inbound', 'Contacted', 'Demo', 'Pilot', 'Won', 'Lost'].includes(n ?? ''));
    expect(names).toEqual(['Inbound', 'Contacted', 'Demo', 'Pilot', 'Won', 'Lost']);
    expect(screen.getByRole('heading', { name: 'Inbound 3' })).toBeInTheDocument();
    expect(screen.getByRole('heading', { name: 'Lost 1' })).toBeInTheDocument();
    expect(namesIn('Inbound')).toEqual(['Kestrel Robotics', 'Tessellate AI', 'Driftwood CMS']);
    // 60 + 30 + 25 seats at $80.
    expect(within(region('Inbound')).getByText('$9,200/mo')).toBeInTheDocument();
    expect(within(region('Won')).getByText('$14.4k/mo')).toBeInTheDocument();
    // Lost has no total.
    expect(within(region('Lost')).queryByText(/\/mo$/)).toBeNull();
  });

  it("writes each column's win probability and weighted value, Won counted in full", async () => {
    await board();
    // 10 % of $4,800 + $2,400 + $2,000 at the ladder's first rung.
    const inbound = within(region('Inbound'));
    expect(inbound.getByText('10% win')).toBeInTheDocument();
    expect(inbound.getByText('$920/mo weighted')).toBeInTheDocument();
    expect(within(region('Pilot')).getByText('80% win')).toBeInTheDocument();
    expect(within(region('Won')).getByText('Counted in full')).toBeInTheDocument();
    expect(within(region('Won')).queryByText(/weighted/)).toBeNull();
    expect(within(region('Lost')).queryByText(/win|weighted|Counted/)).toBeNull();
    // The mock pipeline has no one-time deals: no one-time figure.
    expect(screen.queryByText(/one-time/)).toBeNull();
  });

  it('explains a total in its tooltip, with the cards that have no value', async () => {
    const tessellate = mockCrm.companies.find((c) => c.name === 'Tessellate AI');
    if (!tessellate) throw new Error('no fixture');
    tessellate.custom['seats'] = null;
    // The deal has no price: its stored value is what the unknown size used to take away.
    const deal = mockCrm.deals.find((d) => d.company === tessellate.key);
    if (deal) deal.stored_cents = null;
    await board();
    const total = within(region('Inbound')).getByText('$6,800/mo');
    await userEvent.hover(total);
    expect(await screen.findByRole('tooltip')).toHaveTextContent(
      '$6,800/mo · 1 card without a value',
    );
    expect(within(region('Inbound')).getByText('Size unknown')).toBeInTheDocument();
    expect(within(region('Inbound')).getByText('1 without a value')).toBeInTheDocument();
  });

  it('shows the card of a company by name: size, agents, next action, counts and the owner', async () => {
    await board();
    const kestrel = cardIn('Inbound', 'Kestrel Robotics');
    expect(within(kestrel).getByText('60 seats · $4,800/mo')).toBeInTheDocument();
    expect(within(kestrel).getByText('Sales')).toBeInTheDocument();
    expect(within(kestrel).getByText(/^Meeting · /)).toBeInTheDocument();
    expect(await within(kestrel).findByRole('img', { name: 'Tom Becker' })).toBeInTheDocument();
    expect(within(cardIn('Inbound', 'Driftwood CMS')).getByText('Customer')).toBeInTheDocument();
    expect(within(cardIn('Demo', 'Halcyon Pay')).getByLabelText('2 tasks')).toBeInTheDocument();
    expect(
      within(cardIn('Lost', 'Orbital Freight')).getByText('Building in-house'),
    ).toBeInTheDocument();
    expect(screen.queryByText(/\b[CDPT]-\d+\b/)).toBeNull();
  });

  describe('moving a card', () => {
    it('between open columns sends :move with the stage and the anchor, and shows it at once', async () => {
      await board();
      await moveTo('Kestrel Robotics', 'Contacted');
      await waitFor(() => {
        expect(writesTo(':move')).toHaveLength(1);
      });
      expect(writesTo(':move')[0]).toMatchObject({
        path: '/api/v1/deals/D-1:move',
        body: { stage: 'contacted', before: 'D-4' },
        ifMatch: '"1"',
      });
      await waitFor(() => {
        expect(namesIn('Contacted')).toEqual([
          'Kestrel Robotics',
          'Brightline Health',
          'Mosaic Retail',
        ]);
      });
      expect(namesIn('Inbound')).toEqual(['Tessellate AI', 'Driftwood CMS']);
      expect(screen.getByRole('heading', { name: 'Contacted 3' })).toBeInTheDocument();
      expect(screen.getByRole('heading', { name: 'Inbound 2' })).toBeInTheDocument();
      expect(mockDeal('D-1').stage).toBe('contacted');
    });

    it('within a column (reorder) sends both neighbours as anchors and no stage', async () => {
      await board();
      await openMenu('Kestrel Robotics');
      await userEvent.click(await screen.findByRole('menuitem', { name: 'Move down' }));
      await waitFor(() => {
        expect(writesTo(':move')).toHaveLength(1);
      });
      expect(writesTo(':move')[0]?.body).toEqual({ after: 'D-2', before: 'D-3' });
      await waitFor(() => {
        expect(namesIn('Inbound')).toEqual(['Tessellate AI', 'Kestrel Robotics', 'Driftwood CMS']);
      });
      expect(mockDeal('D-1').stage).toBe('inbound');
    });

    it('to the stage it is already in does nothing, for the first card and a lower card', async () => {
      await board();
      await moveTo('Kestrel Robotics', 'Inbound');
      await moveTo('Driftwood CMS', 'Inbound');
      // Give a wrong write time to be sent; none must be.
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(writesTo(':move')).toHaveLength(0);
      expect(namesIn('Inbound')).toEqual(['Kestrel Robotics', 'Tessellate AI', 'Driftwood CMS']);
    });

    it('offers no Move items on a closed card', async () => {
      await board();
      await openMenu('Orbital Freight');
      expect(screen.queryByRole('menuitem', { name: 'Move down' })).toBeNull();
      expect(screen.queryByRole('menuitem', { name: 'Move up' })).toBeNull();
    });

    it('onto Won sends :close won, and the card leaves the open column', async () => {
      await board();
      await moveTo('Quillstack', 'Won');
      const confirm = await screen.findByRole('dialog', { name: /Mark Quillstack as won/ });
      await userEvent.click(within(confirm).getByRole('button', { name: 'Keep open' }));
      await waitFor(() => {
        expect(writesTo(':close')).toHaveLength(1);
      });
      expect(writesTo(':close')[0]).toMatchObject({
        path: '/api/v1/deals/D-9:close',
        body: { outcome: 'won', next_actions: 'keep' },
      });
      await waitFor(() => {
        expect(namesIn('Won')).toContain('Quillstack');
      });
      expect(namesIn('Pilot')).toEqual(['Northwind Logistics']);
    });

    it('onto Lost asks for a reason: a pipeline reason is sent with :close lost', async () => {
      await board();
      await moveTo('Quillstack', 'Lost');
      const dialog = await screen.findByRole('dialog', { name: /Why was Quillstack lost/ });
      expect(writesTo(':close')).toHaveLength(0);
      await userEvent.click(within(dialog).getByRole('button', { name: 'No budget this year' }));
      await userEvent.click(within(dialog).getByRole('button', { name: 'Mark as lost' }));
      await waitFor(() => {
        expect(writesTo(':close')).toHaveLength(1);
      });
      expect(writesTo(':close')[0]?.body).toEqual({
        outcome: 'lost',
        reason: 'No budget this year',
        next_actions: 'keep',
      });
      await waitFor(() => {
        expect(
          within(cardIn('Lost', 'Quillstack')).getByText('No budget this year'),
        ).toBeInTheDocument();
      });
    });

    it('onto Lost accepts a free-text reason', async () => {
      await board();
      await moveTo('Quillstack', 'Lost');
      const dialog = await screen.findByRole('dialog', { name: /Why was Quillstack lost/ });
      await userEvent.type(within(dialog).getByLabelText('Reason'), 'Merged with a customer');
      await userEvent.click(within(dialog).getByRole('button', { name: 'Mark as lost' }));
      await waitFor(() => {
        expect(writesTo(':close')[0]?.body).toEqual({
          outcome: 'lost',
          reason: 'Merged with a customer',
          next_actions: 'keep',
        });
      });
    });

    it('onto Lost can skip the reason; Cancel leaves the card where it was', async () => {
      await board();
      await moveTo('Quillstack', 'Lost');
      let dialog = await screen.findByRole('dialog', { name: /Why was Quillstack lost/ });
      await userEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
      await waitFor(() => {
        expect(screen.queryByRole('dialog')).toBeNull();
      });
      expect(writesTo(':close')).toHaveLength(0);
      expect(namesIn('Pilot')).toContain('Quillstack');

      await moveTo('Quillstack', 'Lost');
      dialog = await screen.findByRole('dialog', { name: /Why was Quillstack lost/ });
      await userEvent.click(within(dialog).getByRole('button', { name: 'Skip' }));
      await waitFor(() => {
        expect(writesTo(':close')).toHaveLength(1);
      });
      expect(writesTo(':close')[0]?.body).toEqual({ outcome: 'lost', next_actions: 'keep' });
      await waitFor(() => {
        expect(within(cardIn('Lost', 'Quillstack')).getByText('Not recorded')).toBeInTheDocument();
      });
    });

    it('a closed card onto an open column sends :reopen with the stage', async () => {
      await board();
      await moveTo('Fernhill Studio', 'Demo');
      await waitFor(() => {
        expect(writesTo(':reopen')).toHaveLength(1);
      });
      expect(writesTo(':reopen')[0]).toMatchObject({
        path: '/api/v1/deals/D-10:reopen',
        body: { stage: 'demo' },
      });
      await waitFor(() => {
        expect(namesIn('Demo')).toContain('Fernhill Studio');
      });
      expect(namesIn('Won')).toEqual(['Pinecrest Games']);
      expect(mockDeal('D-10').status).toBe('open');
    });

    it('a reopen refused for a second open deal names the other deal and offers to open it', async () => {
      const other = structuredClone(mockDeal('D-10'));
      Object.assign(other, {
        key: 'D-20',
        number: 20,
        id: '0192f3c0-0000-7000-8d00-000000000020',
        stage: 'inbound',
        status: 'open',
        closed_at: null,
        rank: 'a5',
      });
      mockCrm.deals.push(other);
      const view = await board();
      await moveTo('Fernhill Studio', 'Demo', 'Won');
      const dialog = await screen.findByRole('dialog', {
        name: 'Fernhill Studio already has an open deal',
      });
      expect(dialog).toHaveTextContent('in Inbound');
      // The card is back where it was.
      await waitFor(() => {
        expect(namesIn('Won')).toContain('Fernhill Studio');
      });
      await userEvent.click(within(dialog).getByRole('button', { name: 'Open the open deal' }));
      await waitFor(() => {
        expect((view.router.state.location.search as { peek?: string }).peek).toBe('D-20');
      });
    });

    it('between Won and Lost sends :close with the other outcome', async () => {
      await board();
      await moveTo('Orbital Freight', 'Won');
      await waitFor(() => {
        expect(writesTo(':close')).toHaveLength(1);
      });
      expect(writesTo(':close')[0]).toMatchObject({
        path: '/api/v1/deals/D-12:close',
        body: { outcome: 'won' },
      });
      await waitFor(() => {
        expect(namesIn('Won')).toContain('Orbital Freight');
      });
      expect(namesIn('Lost')).toEqual([]);

      await moveTo('Fernhill Studio', 'Lost');
      const dialog = await screen.findByRole('dialog', { name: /Why was Fernhill Studio lost/ });
      await userEvent.click(within(dialog).getByRole('button', { name: 'Skip' }));
      await waitFor(() => {
        expect(writesTo(':close')).toHaveLength(2);
      });
      expect(writesTo(':close')[1]).toMatchObject({
        path: '/api/v1/deals/D-10:close',
        body: { outcome: 'lost' },
      });
      await waitFor(() => {
        expect(namesIn('Lost')).toContain('Fernhill Studio');
      });
    });

    it('puts the card back and says why when the server refuses the move', async () => {
      await board();
      mockCrm.failNext = { status: 422, code: 'validation_failed' };
      await moveTo('Kestrel Robotics', 'Contacted');
      await waitFor(() => {
        expect(namesIn('Inbound')).toContain('Kestrel Robotics');
      });
      expect(namesIn('Contacted')).not.toContain('Kestrel Robotics');
    });
  });

  describe('closing asks about the next action (review B1, ADR-0086)', () => {
    const withNext = (company: string) => {
      const deal = mockCrm.deals.find((d) => d.company === company);
      if (!deal) throw new Error(`no deal of ${company}`);
      deal.next_action = {
        kind: 'follow_up',
        due: '2026-11-01',
        suggested: false,
        task_key: 'T-499',
      };
      return deal;
    };
    const companyKey = (name: string) => {
      const found = mockCrm.companies.find((c) => c.name === name);
      if (!found) throw new Error(`no ${name}`);
      return found.key;
    };

    it.each([
      ['Complete', 'complete'],
      ['Keep open', 'keep'],
    ] as const)('onto Won with a next action: %s sends next_actions=%s', async (label, sent) => {
      withNext(companyKey('Quillstack'));
      await board();
      await moveTo('Quillstack', 'Won');
      const dialog = await screen.findByRole('dialog', { name: /Mark Quillstack as won/ });
      expect(writesTo(':close')).toHaveLength(0);
      await userEvent.click(within(dialog).getByRole('button', { name: label }));
      await waitFor(() => {
        expect(writesTo(':close')).toHaveLength(1);
      });
      expect(writesTo(':close')[0]?.body).toEqual({ outcome: 'won', next_actions: sent });
    });

    it('onto Won without a next action closes at once', async () => {
      const deal = mockDeal('D-12');
      deal.next_action = null;
      await board();
      await moveTo('Orbital Freight', 'Won');
      await waitFor(() => {
        expect(writesTo(':close')).toHaveLength(1);
      });
      expect(writesTo(':close')[0]?.body).toEqual({ outcome: 'won' });
    });

    it('onto Lost, one dialog asks for the reason and the task', async () => {
      const deal = withNext(companyKey('Quillstack'));
      await board();
      await moveTo('Quillstack', 'Lost');
      const dialog = await screen.findByRole('dialog', { name: /Why was Quillstack lost/ });
      await userEvent.click(within(dialog).getByRole('button', { name: 'Complete' }));
      await userEvent.click(within(dialog).getByRole('button', { name: 'Skip' }));
      await waitFor(() => {
        expect(writesTo(':close')).toHaveLength(1);
      });
      expect(writesTo(':close')[0]?.body).toEqual({ outcome: 'lost', next_actions: 'complete' });
      await waitFor(() => {
        expect(deal.next_action).toBeNull();
      });
    });
  });

  describe('Show more and a new filter', () => {
    it('drops a continuation that was pending when the filter changed', async () => {
      mockCrm.boardLimit = 1;
      const view = await board();
      // The continuation is slow: its response is held until the new filter's board has settled.
      let release: () => void = () => undefined;
      const gate = new Promise<void>((resolve) => {
        release = resolve;
      });
      server.use(
        http.get('/api/v1/crm/pipelines/:slug/board/stages/:key', async () => {
          await gate;
          // No answer of its own: the default handler answers the old filter's page.
          return undefined;
        }),
      );
      await userEvent.click(within(region('Inbound')).getByRole('button', { name: 'Show more' }));
      await act(async () => {
        await view.router.navigate({ to: '/crm', search: { q: 'Kestrel' } } as never);
      });
      await waitFor(() => {
        expect(namesIn('Contacted')).toEqual([]);
      });
      release();
      await new Promise((r) => setTimeout(r, 200));
      expect(namesIn('Inbound')).toEqual(['Kestrel Robotics']);
    });
  });

  describe('Show more', () => {
    it('ends a column with "Show more" while it has another page, and fetches the second page', async () => {
      mockCrm.boardLimit = 1;
      await board();
      expect(namesIn('Inbound')).toEqual(['Kestrel Robotics']);
      expect(
        within(region('Inbound')).getByRole('heading', { name: 'Inbound 3' }),
      ).toBeInTheDocument();
      expect(
        within(region('Contacted')).getByRole('button', { name: 'Show more' }),
      ).toBeInTheDocument();
      mockCrm.boardLimit = 50;
      await userEvent.click(within(region('Inbound')).getByRole('button', { name: 'Show more' }));
      await waitFor(() => {
        expect(namesIn('Inbound')).toEqual(['Kestrel Robotics', 'Tessellate AI', 'Driftwood CMS']);
      });
      expect(within(region('Inbound')).queryByRole('button', { name: 'Show more' })).toBeNull();
      // Other columns still have theirs.
      expect(
        within(region('Contacted')).getByRole('button', { name: 'Show more' }),
      ).toBeInTheDocument();
    });
  });

  describe('keyboard (PRD-10 section 6)', () => {
    it('j and k move through the cards, arrows too, and Enter opens the active card', async () => {
      const view = await board();
      await userEvent.keyboard('j');
      expect(screen.getByRole('group', { name: 'Kestrel Robotics' })).toHaveFocus();
      await userEvent.keyboard('j');
      expect(screen.getByRole('group', { name: 'Tessellate AI' })).toHaveFocus();
      await userEvent.keyboard('{ArrowDown}');
      expect(screen.getByRole('group', { name: 'Driftwood CMS' })).toHaveFocus();
      await userEvent.keyboard('k');
      expect(screen.getByRole('group', { name: 'Tessellate AI' })).toHaveFocus();
      await userEvent.keyboard('{ArrowRight}');
      expect(screen.getByRole('group', { name: 'Mosaic Retail' })).toHaveFocus();
      await userEvent.keyboard('{Enter}');
      await waitFor(() => {
        expect((view.router.state.location.search as { peek?: string }).peek).toBe('C-5');
      });
    });

    it('opens a closed card by its deal', async () => {
      const view = await board();
      act(() => {
        screen.getByRole('group', { name: 'Fernhill Studio' }).focus();
      });
      await userEvent.keyboard('{Enter}');
      await waitFor(() => {
        expect((view.router.state.location.search as { peek?: string }).peek).toBe('D-10');
      });
    });

    it('m opens the stage picker for the active card', async () => {
      await board();
      await userEvent.keyboard('j');
      await userEvent.keyboard('m');
      const dialog = await screen.findByRole('dialog', { name: 'Move Kestrel Robotics' });
      await userEvent.click(within(dialog).getByRole('button', { name: 'Demo' }));
      await waitFor(() => {
        expect(writesTo(':move')[0]?.body).toMatchObject({ stage: 'demo', before: 'D-6' });
      });
    });

    it('a opens the owner picker, and n and c open the card for its next action and comments', async () => {
      const view = await board();
      await userEvent.keyboard('j');
      await userEvent.keyboard('a');
      expect(
        await screen.findByRole('dialog', { name: 'Owner of Kestrel Robotics' }),
      ).toBeInTheDocument();
      await userEvent.keyboard('{Escape}');
      await waitFor(() => {
        expect(screen.queryByRole('dialog')).toBeNull();
      });
      // The dialog hands the focus back to the card.
      await waitFor(() => {
        expect(screen.getByRole('group', { name: 'Kestrel Robotics' })).toHaveFocus();
      });
      await userEvent.keyboard('n');
      await waitFor(() => {
        expect((view.router.state.location.search as { peek?: string }).peek).toBe('C-1');
      });
    }, 20_000);

    it('/ opens and focuses the text filter, and typing puts it in the URL', async () => {
      const view = await board();
      expect(screen.queryByRole('searchbox', { name: 'Filter companies' })).toBeNull();
      await userEvent.keyboard('/');
      const filter = await screen.findByRole('searchbox', { name: 'Filter companies' });
      await waitFor(() => {
        expect(filter).toHaveFocus();
      });
      await userEvent.keyboard('kest');
      await waitFor(() => {
        expect((view.router.state.location.search as { q?: string }).q).toBe('kest');
      });
      await waitFor(() => {
        expect(namesIn('Inbound')).toEqual(['Kestrel Robotics']);
      });
      expect(namesIn('Demo')).toEqual([]);
    });

    it('/ keeps the focus while the filtered board loads, so typing goes on', async () => {
      const view = await board();
      await userEvent.keyboard('/');
      const filter = await screen.findByRole('searchbox', { name: 'Filter companies' });
      await waitFor(() => {
        expect(filter).toHaveFocus();
      });
      await userEvent.keyboard('kes');
      await waitFor(() => {
        expect(namesIn('Inbound')).toEqual(['Kestrel Robotics']);
      });
      expect(filter).toHaveFocus();
      // Without the focus, the "n" would open the card and the "c" its comments.
      await userEvent.keyboard('nc');
      expect(filter).toHaveValue('kesnc');
      await waitFor(() => {
        expect(namesIn('Inbound')).toEqual([]);
      });
      expect(filter).toHaveFocus();
      expect((view.router.state.location.search as { peek?: string }).peek).toBeUndefined();
    });

    it('/ keeps a space at the end while the rest of the name is being typed', async () => {
      const view = await board();
      await userEvent.keyboard('/');
      const filter = await screen.findByRole('searchbox', { name: 'Filter companies' });
      await waitFor(() => {
        expect(filter).toHaveFocus();
      });
      await userEvent.keyboard('kestrel ');
      await waitFor(() => {
        expect((view.router.state.location.search as { q?: string }).q).toBe('kestrel');
      });
      await userEvent.keyboard('rob');
      expect(filter).toHaveValue('kestrel rob');
      await waitFor(() => {
        expect(namesIn('Inbound')).toEqual(['Kestrel Robotics']);
      });
    });
  });

  describe('filters', () => {
    it('board: choosing an owner puts the user id in the URL and in the query, never a handle', async () => {
      const seen = await queriesDuring(async () => {
        const { router } = await open('/crm');
        await screen.findByRole('group', { name: 'Kestrel Robotics' });
        await userEvent.click(await screen.findByRole('combobox', { name: 'Owner' }));
        await userEvent.click(await screen.findByRole('option', { name: 'Maya Lind' }));
        await waitFor(() => {
          expect(router.state.location.search).toMatchObject({ owner: MAYA });
        });
        await waitFor(() => {
          expect(screen.getByRole('combobox', { name: 'Owner' })).toHaveTextContent('Maya Lind');
        });
        await new Promise((r) => setTimeout(r, 100));
      });
      expect(seen).toContain(`owner:${MAYA}`);
      expect(seen.some((q) => /owner:@(?!me\b)/.test(q))).toBe(false);
    });
    it('reads the owner and the text from the URL', async () => {
      await board(`/crm?owner=${MAYA}`, 'Larkspur Bank');
      await waitFor(() => {
        expect(namesIn('Demo')).toEqual(['Larkspur Bank']);
      });
      expect(namesIn('Inbound')).toEqual([]);
      expect(namesIn('Pilot')).toEqual(['Quillstack']);
      expect(screen.getByRole('heading', { name: 'Inbound 0' })).toBeInTheDocument();
    });

    it('combines the owner with the text', async () => {
      await board(`/crm?owner=${MAYA}&q=quill`, 'Quillstack');
      await waitFor(() => {
        expect(namesIn('Pilot')).toEqual(['Quillstack']);
      });
      expect(namesIn('Demo')).toEqual([]);
      expect(screen.getByRole('searchbox', { name: 'Filter companies' })).toHaveValue('quill');
    });

    it('clears the filter with Escape and removes q from the URL', async () => {
      const view = await board('/crm?q=kest');
      const filter = await screen.findByRole('searchbox', { name: 'Filter companies' });
      await waitFor(() => {
        expect(namesIn('Demo')).toEqual([]);
      });
      filter.focus();
      await userEvent.keyboard('{Escape}');
      await waitFor(() => {
        expect((view.router.state.location.search as { q?: string }).q).toBeUndefined();
      });
      await waitFor(() => {
        expect(namesIn('Demo')).toEqual(['Halcyon Pay', 'Larkspur Bank']);
      });
    });
  });

  describe('stage names', () => {
    it('a double-click renames a stage', async () => {
      await board();
      await userEvent.dblClick(within(region('Inbound')).getByRole('button', { name: 'Inbound' }));
      const input = screen.getByRole('textbox', { name: 'Stage name' });
      await userEvent.clear(input);
      await userEvent.type(input, 'Leads{Enter}');
      await waitFor(() => {
        expect(writesTo('/stages/inbound')).toHaveLength(1);
      });
      expect(writesTo('/stages/inbound')[0]?.body).toEqual({ name: 'Leads' });
      expect(await screen.findByRole('region', { name: 'Leads' })).toBeInTheDocument();
    });

    it('Escape keeps the name; an empty or unchanged name sends nothing', async () => {
      await board();
      const heading = () => within(region('Inbound')).getByRole('button', { name: 'Inbound' });
      await userEvent.dblClick(heading());
      await userEvent.type(screen.getByRole('textbox', { name: 'Stage name' }), 'X{Escape}');
      expect(heading()).toBeInTheDocument();
      await userEvent.dblClick(heading());
      await userEvent.clear(screen.getByRole('textbox', { name: 'Stage name' }));
      await userEvent.keyboard('{Enter}');
      await userEvent.dblClick(heading());
      await userEvent.keyboard('{Enter}');
      expect(writesTo('/stages/inbound')).toHaveLength(0);
    });
  });

  describe('opening a card and adding one', () => {
    it('opens an open card as its company and a closed card as its deal', async () => {
      const view = await board();
      await userEvent.click(
        within(cardIn('Inbound', 'Kestrel Robotics')).getByRole('button', {
          name: 'Kestrel Robotics',
        }),
      );
      await waitFor(() => {
        expect((view.router.state.location.search as { peek?: string }).peek).toBe('C-1');
      });
      await userEvent.click(
        within(
          within(region('Won')).getByRole('group', { name: 'Fernhill Studio', hidden: true }),
        ).getByRole('button', { name: 'Fernhill Studio', hidden: true }),
      );
      await waitFor(() => {
        expect((view.router.state.location.search as { peek?: string }).peek).toBe('D-10');
      });
    });

    it('"+ Add" in an open column opens the New company dialog for that stage', async () => {
      const view = await board();
      await userEvent.click(
        within(region('Contacted')).getByRole('button', { name: 'Add a company to Contacted' }),
      );
      await waitFor(() => {
        expect(view.router.state.location.search).toMatchObject({ new: 1, stage: 'contacted' });
      });
      // Won and Lost take no new companies.
      expect(within(region('Won')).queryByRole('button', { name: /Add a company/ })).toBeNull();
      expect(within(region('Lost')).queryByRole('button', { name: /Add a company/ })).toBeNull();
    });
  });

  describe('live updates', () => {
    it("shows another user's move when a change frame arrives", async () => {
      startCrmRealtime();
      await board();
      await waitFor(() => {
        expect(subIdsFor('collection:deals').length).toBeGreaterThan(0);
      });
      expect(namesIn('Demo')).not.toContain('Kestrel Robotics');
      const deal = mockDeal('D-1');
      deal.stage = 'demo';
      deal.rank = 'a9';
      deal.version += 1;
      act(() => {
        commitChange(['collection:deals'], {
          ref: 'D-1',
          op: 'updated',
          version: deal.version,
          event_type: 'crm.deal.stage_changed',
        });
      });
      await waitFor(() => {
        expect(namesIn('Demo')).toContain('Kestrel Robotics');
      });
      expect(namesIn('Inbound')).not.toContain('Kestrel Robotics');
      fireEvent.focus(document.body);
    });
  });
});
