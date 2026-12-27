import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockCrm } from '@/mocks/crm';
import { MOCK_USERS } from '@/mocks/fixtures';
import { open, server, setupCrmWorld } from './harness';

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

/** The table as it is now: the list swaps its table out while it reads, so look it up each time. */
const table = async (name: string) => {
  await screen.findByRole('table', { name });
  return {
    getAllByRole: (...a: Parameters<typeof screen.getAllByRole>) =>
      within(screen.getByRole('table', { name })).getAllByRole(...a),
    getByRole: (...a: Parameters<typeof screen.getByRole>) =>
      within(screen.getByRole('table', { name })).getByRole(...a),
    getByText: (...a: Parameters<typeof screen.getByText>) =>
      within(screen.getByRole('table', { name })).getByText(...a),
    queryByText: (...a: Parameters<typeof screen.queryByText>) =>
      screen.queryByRole('table', { name })
        ? within(screen.getByRole('table', { name })).queryByText(...a)
        : null,
    findByText: (...a: Parameters<typeof screen.findByText>) =>
      screen.findByRole('table', { name }).then((t) => within(t).findByText(...a)),
  };
};
const bodyRows = (view: Awaited<ReturnType<typeof table>>) => view.getAllByRole('row').slice(1);
const rowOf = (view: Awaited<ReturnType<typeof table>>, name: string) => {
  const found = bodyRows(view).find((r: HTMLElement) => within(r).queryByText(name) !== null);
  if (!found) throw new Error(`no row for ${name}`);
  return found;
};

describe('Companies list (S5)', { timeout: 20_000 }, () => {
  it('companies: choosing an owner puts the user id in the URL and in the query, never a handle', async () => {
    const seen = await queriesDuring(async () => {
      const { router } = await open('/crm/companies');
      await table('Companies');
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

  it('contacts: choosing an owner puts the user id in the URL and in the query, never a handle', async () => {
    const seen = await queriesDuring(async () => {
      const { router } = await open('/crm/people');
      await table('Contacts');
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
  it('has the mockup columns plus Last activity', async () => {
    await open('/crm/companies');
    const view = await table('Companies');
    const heads = view.getAllByRole('columnheader').map((h) => h.textContent);
    expect(heads).toEqual([
      'Company',
      'Stage',
      'Owner',
      'Seats',
      'Value',
      'Use cases',
      'Next action',
      'Signals',
      'Last activity',
    ]);
  });

  it('shows a company as the mockup does: name over its site in mono, stage, owner, size, value, agents, next action', async () => {
    await open('/crm/companies');
    const view = await table('Companies');
    await view.findByText('Kestrel Robotics');
    await waitFor(() => {
      expect(within(rowOf(view, 'Kestrel Robotics')).getByText(/Meeting · /)).toBeVisible();
    });
    const row = within(rowOf(view, 'Kestrel Robotics'));
    expect(row.getByText('kestrel-robotics.example')).toHaveClass('font-mono');
    expect(row.getByText('Inbound')).toBeVisible();
    expect(row.getByRole('img', { name: /Tom/ })).toBeVisible();
    expect(row.getByText('60')).toBeVisible();
    expect(row.getByText('$4,800/mo')).toBeVisible();
    expect(row.getByText('Sales')).toBeVisible();
    // The fixture's next action is long past: it reads red.
    expect(row.getByText(/^Meeting · /)).toHaveClass('text-bad-ink');
  });

  it('shows the closed stage and the agents of a company without an open deal, from its row alone', async () => {
    await open('/crm/companies?view=all');
    const view = await table('Companies');
    await view.findByText('Orbital Freight');
    const row = within(rowOf(view, 'Orbital Freight'));
    // C-12 has only a lost deal: its row says Lost, and Use cases still shows.
    expect(row.getByText('Lost')).toBeVisible();
    const agents = (mockCrm.companies.find((c) => c.key === 'C-12')?.custom['use_cases'] ??
      []) as string[];
    if (agents.length > 0) expect(row.getByText(agents.join(', '))).toBeVisible();
  });

  it('does not join the full board for the list', async () => {
    const seen: string[] = [];
    const watch = ({ request }: { request: Request }) => {
      seen.push(request.url);
    };
    server.events.on('request:start', watch);
    await open('/crm/companies');
    const view = await table('Companies');
    await view.findByText('Kestrel Robotics');
    server.events.removeListener('request:start', watch);
    expect(seen.filter((u) => u.includes('limit_per_stage=200'))).toEqual([]);
  });

  it('shows dashes for what is not known and "Unassigned" for no owner', async () => {
    await open('/crm/companies');
    const view = await table('Companies');
    const row = within(rowOf(view, 'Tessellate AI'));
    await waitFor(() => {
      expect(row.getAllByText('–').length).toBeGreaterThanOrEqual(1);
    });
    expect(row.getByTitle('Unassigned')).toBeVisible();
  });

  it('counts every relevant company and opens a row as its drawer', async () => {
    const user = userEvent.setup();
    const { router } = await open('/crm/companies');
    const view = await table('Companies');
    await view.findByText('Kestrel Robotics');
    await user.click(within(rowOf(view, 'Kestrel Robotics')).getByText('Inbound'));
    await waitFor(() => {
      expect(router.state.location.search.peek).toBe('C-1');
    });
    expect(router.state.location.pathname).toBe('/crm/companies');
    expect(await screen.findByRole('dialog', { name: 'Kestrel Robotics' })).toBeVisible();
  });

  describe('views', () => {
    it('offers Relevant, All and Hidden; Relevant is the default and Hidden lists hidden companies', async () => {
      const user = userEvent.setup();
      const hidden = mockCrm.companies.find((c) => c.name === 'Brightline Health');
      if (!hidden) throw new Error('no fixture');
      hidden.status = 'hidden';
      const { router } = await open('/crm/companies');
      const view = await table('Companies');
      await view.findByText('Kestrel Robotics');
      const views = screen.getByRole('group', { name: 'View' });
      expect(within(views).getByRole('button', { name: 'Relevant' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
      expect(view.queryByText('Brightline Health')).toBeNull();
      await user.click(within(views).getByRole('button', { name: 'Hidden' }));
      await waitFor(() => {
        expect(router.state.location.search.view).toBe('hidden');
      });
      expect(await view.findByText('Brightline Health')).toBeVisible();
      expect(view.queryByText('Kestrel Robotics')).toBeNull();
      expect(within(views).getByRole('button', { name: 'Hidden' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
      await user.click(within(views).getByRole('button', { name: 'All' }));
      expect(await view.findByText('Kestrel Robotics')).toBeVisible();
    });

    it('always sends the view: Relevant leaves out hidden and background companies, All only the hidden, Hidden only the hidden', async () => {
      const user = userEvent.setup();
      const named = (name: string) => {
        const found = mockCrm.companies.find((c) => c.name === name);
        if (!found) throw new Error(`no fixture ${name}`);
        return found;
      };
      // Hidden: out of Relevant and All.
      named('Brightline Health').status = 'hidden';
      // Background: active, but no owner, no open deal and no meeting around.
      const background = named('Mosaic Retail');
      background.owner_id = null;
      background.last_meeting_at = null;
      background.next_meeting_at = null;
      for (const d of mockCrm.deals) if (d.company === background.key) d.status = 'lost';
      // No owner but an open deal: still relevant.
      expect(named('Tessellate AI').owner_id).toBeNull();
      const sent: (string | null)[] = [];
      const watch = ({ request }: { request: Request }) => {
        const url = new URL(request.url);
        // The list reads 50 rows a page; other reads (the owner select, counts) have their own limits.
        if (url.pathname === '/api/v1/companies' && url.searchParams.get('limit') === '50')
          sent.push(url.searchParams.get('view'));
      };
      server.events.on('request:start', watch);
      const { router } = await open('/crm/companies');
      const view = await table('Companies');
      await view.findByText('Kestrel Robotics');
      expect(sent).toContain('relevant');
      expect(sent).not.toContain(null);
      expect(view.queryByText('Brightline Health')).toBeNull();
      expect(view.queryByText('Mosaic Retail')).toBeNull();
      expect(view.getByText('Tessellate AI')).toBeVisible();
      const views = screen.getByRole('group', { name: 'View' });
      await user.click(within(views).getByRole('button', { name: 'All' }));
      expect(await view.findByText('Mosaic Retail')).toBeVisible();
      expect(view.queryByText('Brightline Health')).toBeNull();
      await user.click(within(views).getByRole('button', { name: 'Hidden' }));
      await waitFor(() => {
        expect(router.state.location.search.view).toBe('hidden');
      });
      expect(await view.findByText('Brightline Health')).toBeVisible();
      expect(view.queryByText('Mosaic Retail')).toBeNull();
      expect(view.queryByText('Kestrel Robotics')).toBeNull();
      server.events.removeListener('request:start', watch);
    });

    it('counts the Companies tab over the same Relevant view', async () => {
      const named = (name: string) => {
        const found = mockCrm.companies.find((c) => c.name === name);
        if (!found) throw new Error(`no fixture ${name}`);
        return found;
      };
      named('Brightline Health').status = 'hidden';
      const background = named('Mosaic Retail');
      background.owner_id = null;
      background.last_meeting_at = null;
      background.next_meeting_at = null;
      for (const d of mockCrm.deals) if (d.company === background.key) d.status = 'lost';
      const relevant = mockCrm.companies.filter(
        (c) =>
          c.name !== 'Brightline Health' && c.name !== 'Mosaic Retail' && c.status === 'active',
      ).length;
      await open('/crm/companies');
      const tab = await screen.findByRole('link', { name: /Companies/ });
      await waitFor(() => {
        expect(tab).toHaveTextContent(String(relevant));
      });
    });

    it('reads the view from the URL', async () => {
      await open('/crm/companies?view=all');
      expect(
        within(await screen.findByRole('group', { name: 'View' })).getByRole('button', {
          name: 'All',
        }),
      ).toHaveAttribute('aria-pressed', 'true');
    });
  });

  describe('filters', () => {
    it('filters by the platform syntax in the box and keeps it in the URL', async () => {
      const user = userEvent.setup();
      const { router } = await open('/crm/companies');
      const view = await table('Companies');
      await view.findByText('Kestrel Robotics');
      await user.type(screen.getByRole('searchbox', { name: 'Filter companies' }), 'stage:pilot');
      await waitFor(() => {
        expect(router.state.location.search.q).toBe('stage:pilot');
      });
      await waitFor(() => {
        expect(view.queryByText('Kestrel Robotics')).toBeNull();
      });
      expect(await view.findByText('Northwind Logistics')).toBeVisible();
    });

    it('reads the filter and the owner from the URL', async () => {
      await open(`/crm/companies?owner=${MAYA}&q=relationship%3Aprospect`);
      const view = await table('Companies');
      await waitFor(() => {
        expect(bodyRows(view).length).toBeGreaterThan(0);
      });
      expect(screen.getByRole('searchbox', { name: 'Filter companies' })).toHaveValue(
        'relationship:prospect',
      );
    });

    it('offers the owner, stage, source, relationship and every profile question as filters', async () => {
      const user = userEvent.setup();
      await open('/crm/companies');
      await user.click(await screen.findByRole('button', { name: 'Add filter' }));
      const menu = await screen.findByRole('menu');
      for (const name of [
        'Stage',
        'Source',
        'Relationship',
        'Seats',
        'Use cases',
        'Industry',
        'Languages',
      ])
        expect(within(menu).getByRole('menuitem', { name })).toBeVisible();
      await user.click(within(menu).getByRole('menuitem', { name: 'Stage' }));
      expect(screen.getByRole('searchbox', { name: 'Filter companies' })).toHaveValue('stage:');
    });

    it('says what is wrong with a filter the server refuses', async () => {
      const user = userEvent.setup();
      await open('/crm/companies');
      await table('Companies');
      await user.type(screen.getByRole('searchbox', { name: 'Filter companies' }), 'nonsense:1');
      expect(await screen.findByRole('alert')).toHaveTextContent(/filter/i);
    });

    it('says when nothing matches', async () => {
      await open('/crm/companies?q=zzzz');
      expect(await screen.findByText('No companies match.')).toBeVisible();
    });
  });

  it('sorts by a column header', async () => {
    const user = userEvent.setup();
    const { router } = await open('/crm/companies');
    const view = await table('Companies');
    await view.findByText('Kestrel Robotics');
    await user.click(view.getByRole('button', { name: 'Seats' }));
    await waitFor(() => {
      expect(router.state.location.search.sort).toBe('custom.seats');
    });
    await waitFor(() => {
      expect(view.getByRole('columnheader', { name: /Seats/ })).toHaveAttribute(
        'aria-sort',
        'ascending',
      );
    });
    await user.click(view.getByRole('button', { name: /Seats/ }));
    await waitFor(() => {
      expect(router.state.location.search.sort).toBe('-custom.seats');
    });
  });
});

describe('Contacts list (S5)', { timeout: 20_000 }, () => {
  it('has the mockup columns', async () => {
    await open('/crm/people');
    const view = await table('Contacts');
    expect(view.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Name',
      'Title',
      'Company',
      'Email',
      'Last call',
    ]);
  });

  it('shows a person: name, title, company as a chip, the address in mono, the last call', async () => {
    await open('/crm/people');
    const view = await table('Contacts');
    await view.findByText('Jonas Weber');
    const row = within(rowOf(view, 'Jonas Weber'));
    expect(row.getByText('Head of Engineering')).toBeVisible();
    expect(await row.findByRole('link', { name: /Kestrel Robotics/ })).toBeVisible();
    expect(await row.findByText('jonas@kestrel-robotics.example')).toHaveClass('font-mono');
    expect(row.getByText('Oct 15')).toBeVisible();
  });

  it('narrows the contacts to the people of the selected owner and follows a change of owner', async () => {
    const primaryCompany = (personKey: string) => {
      const homes = mockCrm.companies.filter((c) =>
        c.contacts.some((x) => x.person === personKey && x.current),
      );
      return (
        homes.find((c) => c.contacts.some((x) => x.person === personKey && x.primary)) ?? homes[0]
      );
    };
    const ownerOf = (personKey: string) => primaryCompany(personKey)?.owner_id ?? null;
    const owners = [...new Set(mockCrm.persons.map((p) => ownerOf(p.key)))].filter(
      (o): o is string => o !== null,
    );
    const [first, second] = owners;
    if (!first || !second) throw new Error('the fixtures need two owners');
    const names = (id: string) =>
      mockCrm.persons.filter((p) => ownerOf(p.key) === id).map((p) => p.full_name);
    const { router } = await open(`/crm/people?owner=${encodeURIComponent(first)}`);
    const view = await table('Contacts');
    await waitFor(() => {
      expect(bodyRows(view).length).toBe(names(first).length);
    });
    for (const name of names(first)) expect(view.getByText(name)).toBeVisible();
    for (const name of names(second)) expect(view.queryByText(name)).toBeNull();
    await router.navigate({
      to: '/crm/people',
      search: { owner: second },
    });
    await waitFor(() => {
      expect(bodyRows(view).length).toBe(names(second).length);
    });
    for (const name of names(second)) expect(view.getByText(name)).toBeVisible();
    for (const name of names(first)) expect(view.queryByText(name)).toBeNull();
  });

  it('shows "–" when there was no call', async () => {
    await open('/crm/people');
    const view = await table('Contacts');
    await view.findByText('Lea Moreau');
    expect(within(rowOf(view, 'Lea Moreau')).getByText('–')).toBeVisible();
  });

  it('masks the address for a viewer without the PII class, and never shows the full one', async () => {
    await open('/crm/people', { user: 1 });
    const view = await table('Contacts');
    await view.findByText('Jonas Weber');
    expect(await view.findByText('j•••@kestrel-robotics.example')).toBeVisible();
    expect(view.queryByText('jonas@kestrel-robotics.example')).toBeNull();
  });

  it('reads each address from the list row, not one person read per row', async () => {
    const seen: string[] = [];
    const watch = ({ request }: { request: Request }) => {
      seen.push(new URL(request.url).pathname);
    };
    server.events.on('request:start', watch);
    await open('/crm/people');
    const view = await table('Contacts');
    await view.findByText('jonas@kestrel-robotics.example');
    server.events.removeListener('request:start', watch);
    expect(seen.filter((p) => /\/people\/P-\d+$/.test(p))).toEqual([]);
  });

  it('opens the person from a row', async () => {
    const user = userEvent.setup();
    const { router } = await open('/crm/people');
    const view = await table('Contacts');
    await view.findByText('Jonas Weber');
    await user.click(within(rowOf(view, 'Jonas Weber')).getByText('Head of Engineering'));
    await waitFor(() => {
      expect(router.state.location.search.peek).toBe('P-1');
    });
  });

  it('filters by name from the box', async () => {
    const user = userEvent.setup();
    await open('/crm/people');
    const view = await table('Contacts');
    await view.findByText('Jonas Weber');
    await user.type(screen.getByRole('searchbox', { name: 'Filter contacts' }), 'lea');
    await waitFor(() => {
      expect(view.queryByText('Jonas Weber')).toBeNull();
    });
    expect(view.getByText('Lea Moreau')).toBeVisible();
  });
});
