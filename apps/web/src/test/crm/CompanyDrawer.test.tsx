import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockCrm } from '@/mocks/crm';
import { addMockLoopProposal } from '@/mocks/review';
import { open, setupCrmWorld, writesTo } from './harness';

setupCrmWorld();

const drawerOf = (name: string) => screen.findByRole('dialog', { name });
const company = (key: string) => {
  const found = mockCrm.companies.find((c) => c.key === key);
  if (!found) throw new Error(`no ${key}`);
  return found;
};
const dealOf = (key: string) => {
  const found = mockCrm.deals.find((d) => d.company === key);
  if (!found) throw new Error(`no deal of ${key}`);
  return found;
};

describe('Company drawer (S3)', { timeout: 20_000 }, () => {
  it('shows the mockup sections: Signals from analytics, and Revenue only for a paying company', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    expect(await drawer.findByRole('heading', { name: 'Kestrel Robotics' })).toBeVisible();
    expect(drawer.getByText('Company')).toBeVisible();
    for (const name of ['Profile', 'Contacts', 'Meetings', 'Tasks and notes'])
      expect(await drawer.findByRole('heading', { name })).toBeVisible();
    expect(await drawer.findByRole('heading', { name: /Activity|Comments/ })).toBeVisible();
    expect(await drawer.findByRole('heading', { name: 'Signals from analytics' })).toBeVisible();
    // Kestrel Robotics pays nothing: no Revenue section (the paying ones are in DrawerRevenue).
    expect(drawer.queryByRole('heading', { name: 'Revenue' })).toBeNull();
  });

  it('writes the title block: website, stage since, source', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    await drawer.findByRole('heading', { name: 'Kestrel Robotics' });
    // The website is in the title block (mono) and again as the Website property.
    expect(drawer.getAllByText('kestrel-robotics.example')[0]).toHaveClass('font-mono');
    expect(drawer.getByText(/Inbound since Oct 17/)).toBeVisible();
    // The source is a read-only property now, not part of the subline.
    expect(drawer.queryByText(/source:/)).toBeNull();
  });

  it('lists the properties: stage, owner, next action, source and website', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    expect(await drawer.findByRole('button', { name: 'Stage: Inbound' })).toBeVisible();
    expect(drawer.getByRole('button', { name: /^Owner: / })).toBeVisible();
    expect(drawer.getByRole('button', { name: /^Next action: / })).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Website: kestrel-robotics.example' })).toBeVisible();
    expect(drawer.getByText('Signup from /pricing')).toBeVisible();
    // Owner and Next action left the Profile.
    const profile = within(await drawer.findByRole('region', { name: 'Profile' }));
    expect(profile.queryByText('Owner')).toBeNull();
    expect(profile.queryByText('Next action')).toBeNull();
  });

  it('renames the company in place through the company patch', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    await user.click(await drawer.findByRole('button', { name: 'Kestrel Robotics' }));
    const field = await drawer.findByRole('textbox', { name: 'Company name' });
    await user.clear(field);
    await user.type(field, 'Kestrel Aerospace{Enter}');
    await waitFor(() => {
      expect(writesTo('/companies/C-1')).toHaveLength(1);
    });
    expect(writesTo('/companies/C-1')[0]?.body).toMatchObject({ name: 'Kestrel Aerospace' });
  });

  it('Escape drops a rename without writing', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    await user.click(await drawer.findByRole('button', { name: 'Kestrel Robotics' }));
    const field = await drawer.findByRole('textbox', { name: 'Company name' });
    await user.type(field, ' X{Escape}');
    expect(drawer.queryByRole('textbox', { name: 'Company name' })).toBeNull();
    expect(writesTo('/companies/C-1')).toHaveLength(0);
  });

  it('sets the website from the Website property', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    await user.click(await drawer.findByRole('button', { name: /^Website: / }));
    const field = await screen.findByRole('textbox', { name: 'Website' });
    await user.clear(field);
    await user.type(field, 'kestrel.example{Enter}');
    await waitFor(() => {
      expect(writesTo('/companies/C-1')).toHaveLength(1);
    });
    expect(writesTo('/companies/C-1')[0]?.body).toMatchObject({ website: 'kestrel.example' });
  });

  it('lists the profile with the seat count (no quote), tags and Other (value)', async () => {
    company('C-1').custom['languages'] = ['English', 'Dutch'];
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    const profile = within(await drawer.findByRole('region', { name: 'Profile' }));
    const row = (label: string) => profile.getByText(label).nextElementSibling as HTMLElement;
    await waitFor(() => {
      expect(row('Seats')).toHaveTextContent(/^60/);
    });
    expect(row('Org size')).toHaveTextContent(/^220/);
    expect(within(row('Use cases')).getByText('Sales')).toHaveClass('tag');
    expect(row('Industry')).toHaveTextContent('Software');
    expect(row('Regions')).toHaveTextContent('Europe');
    await waitFor(() => {
      expect(row('Languages')).toHaveTextContent('English, Other (Dutch)');
    });
    expect(row('Existing customer')).toHaveTextContent(/^No/);
    expect(profile.queryByText('Pilot started')).toBeNull();
  });

  it('shows Pilot started for a deal in the pilot', async () => {
    await open('/crm?peek=C-8');
    const pilot = within(await drawerOf('Northwind Logistics'));
    expect(await pilot.findByText('Pilot started')).toBeVisible();
    expect(pilot.getByText('Pilot started').nextElementSibling).toHaveTextContent('Sep 28');
  });

  it('marks fields with their source and names it on hover', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    const marker = await drawer.findByRole('button', { name: 'Source of Seats' });
    await user.hover(marker);
    const card = await screen.findByRole('tooltip');
    expect(card).toHaveTextContent(/Filled in by/);
    expect(card).toHaveTextContent(/Oct 17/);
    // A person's edit names the person, not an id.
    await user.unhover(marker);
    const owner = await drawer.findByRole('button', { name: 'Source of Org size' });
    expect(owner).toBeVisible();
  });

  it('names a person for a human edit', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-4');
    const drawer = within(await drawerOf('Brightline Health'));
    await user.hover(await drawer.findByRole('button', { name: 'Source of Seats' }));
    const card = await screen.findByRole('tooltip');
    await waitFor(() => {
      expect(card).toHaveTextContent(/Edited by Tom Becker/);
    });
  });

  it('shows the loop line with "N to review" from the pending proposals of the company', async () => {
    addMockLoopProposal(40, { target_ref: 'C-1' });
    addMockLoopProposal(41, { target_ref: 'C-1' });
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    expect(await drawer.findByText(/Profile filled in by/)).toBeVisible();
    const pill = await drawer.findByRole('link', { name: '2 to review' });
    expect(pill).toHaveAttribute('href', expect.stringContaining('/inbox/review'));
    expect(pill).toHaveAttribute('href', expect.stringContaining('target=C-1'));
  });

  it('offers "N to review" for pending proposals even when no loop has written a field yet', async () => {
    addMockLoopProposal(42, { target_ref: 'C-4' });
    await open('/crm?peek=C-4');
    const drawer = within(await drawerOf('Brightline Health'));
    const pill = await drawer.findByRole('link', { name: '1 to review' });
    expect(pill).toHaveAttribute('href', expect.stringContaining('target=C-4'));
    expect(drawer.queryByText(/Profile filled in by/)).toBeNull();
  });

  it('has no loop line for a company nobody enriched, and no pill when nothing waits', async () => {
    await open('/crm?peek=C-4');
    const drawer = within(await drawerOf('Brightline Health'));
    await drawer.findByRole('heading', { name: 'Brightline Health' });
    expect(drawer.queryByText(/Profile filled in by/)).toBeNull();
    expect(drawer.queryByRole('link', { name: /to review/ })).toBeNull();
  });

  it('changes the stage; Won and Lost go through close', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    await user.click(await drawer.findByRole('button', { name: /^Stage: / }));
    await user.click(await screen.findByRole('option', { name: 'Demo' }));
    await waitFor(() => {
      expect(dealOf('C-1').stage).toBe('demo');
    });
    expect(await drawer.findByText(/Demo since/)).toBeVisible();
    await user.click(await drawer.findByRole('button', { name: /^Stage: / }));
    await user.click(await screen.findByRole('option', { name: 'Won' }));
    await user.click(await screen.findByRole('button', { name: 'Keep open' }));
    await waitFor(() => {
      expect(writesTo(':close')).toHaveLength(1);
    });
    expect(writesTo(':close')[0]?.body).toMatchObject({ outcome: 'won', next_actions: 'keep' });
    expect(writesTo(':close')[0]?.ifMatch).toMatch(/^"\d+"$/);
    expect(dealOf('C-1').status).toBe('won');
  });

  it('changes the owner through the company', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-2');
    const drawer = within(await drawerOf('Tessellate AI'));
    await user.click(await drawer.findByRole('button', { name: /^Owner: / }));
    await user.click(await screen.findByRole('option', { name: /Tom Becker/ }));
    await waitFor(() => {
      expect(writesTo('/companies/C-2')).toHaveLength(1);
    });
    expect(writesTo('/companies/C-2')[0]?.body).toMatchObject({
      owner_id: expect.any(String) as string,
    });
  });

  it('lists contacts by name with the title and the email', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    const contacts = within(await drawer.findByRole('region', { name: 'Contacts' }));
    expect(await contacts.findByRole('link', { name: 'Jonas Weber' })).toBeVisible();
    expect(contacts.getByText('Head of Engineering')).toBeVisible();
    expect(contacts.getByText('jonas@kestrel-robotics.example')).toBeVisible();
  });

  it('masks emails for a viewer without crm.pii', async () => {
    await open('/crm?peek=C-1', { user: 1 });
    const drawer = within(await drawerOf('Kestrel Robotics'));
    const contacts = within(await drawer.findByRole('region', { name: 'Contacts' }));
    expect(await contacts.findByText(/^j•+@kestrel-robotics\.example$/)).toBeVisible();
    expect(contacts.queryByText('jonas@kestrel-robotics.example')).toBeNull();
  });

  it('says so when a company has no contacts or calls', async () => {
    company('C-2').contacts = [];
    await open('/crm?peek=C-2');
    const drawer = within(await drawerOf('Tessellate AI'));
    expect(await drawer.findByText('No contacts yet')).toBeVisible();
    expect(
      drawer.getByText(
        'No calls yet. The recorder links calls here when an attendee’s email matches.',
      ),
    ).toBeVisible();
  });

  it('offers New note and Attach a page for the company', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    const links = within(await drawer.findByRole('region', { name: 'Tasks and notes' }));
    expect(await links.findByRole('link', { name: 'New note' })).toHaveAttribute(
      'href',
      expect.stringContaining('attach=C-1'),
    );
    expect(links.getByRole('link', { name: 'Attach a page' })).toHaveAttribute(
      'href',
      expect.stringContaining('attach=C-1'),
    );
  });

  it('renders the activity stream of the company', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    expect(await drawer.findByText('No comments yet.')).toBeVisible();
  });
});

describe('Closed deals in the drawer', { timeout: 20_000 }, () => {
  it('?peek=D-n selects that deal: outcome, reason and Reopen', async () => {
    const lost = mockCrm.deals.find((d) => d.stage === 'lost');
    if (!lost) throw new Error('no lost deal');
    await open(`/crm?peek=${lost.key}`);
    const drawer = within(await drawerOf('Orbital Freight'));
    const outcome = await drawer.findByRole('status', { name: 'Deal outcome' });
    expect(outcome).toHaveTextContent(/^Lost on [A-Z][a-z]{2} \d+ · Building in-house/);
    expect(await drawer.findByRole('button', { name: 'Stage: Lost' })).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Reopen' })).toBeVisible();
  });

  it('Reopen returns the deal to an open stage through :reopen and keeps the selection in the URL', async () => {
    const user = userEvent.setup();
    const lost = mockCrm.deals.find((d) => d.stage === 'lost');
    if (!lost) throw new Error('no lost deal');
    const { router } = await open(`/crm?peek=${lost.key}`);
    const drawer = within(await drawerOf('Orbital Freight'));
    await user.click(await drawer.findByRole('button', { name: 'Reopen' }));
    await user.click(await screen.findByRole('menuitem', { name: /Demo/ }));
    await waitFor(() => {
      expect(writesTo(':reopen')).toHaveLength(1);
    });
    expect(writesTo(':reopen')[0]?.body).toEqual({ stage: 'demo' });
    expect(await drawer.findByText(/Demo since/)).toBeVisible();
    expect(drawer.queryByRole('button', { name: 'Reopen' })).toBeNull();
    expect(router.state.location.search.peek).toBe(lost.key);
  });

  it('a closed deal changes outcome through :close from the stage select', async () => {
    const user = userEvent.setup();
    const lost = mockCrm.deals.find((d) => d.stage === 'lost');
    if (!lost) throw new Error('no lost deal');
    await open(`/crm?peek=${lost.key}`);
    const drawer = within(await drawerOf('Orbital Freight'));
    await user.click(await drawer.findByRole('button', { name: /^Stage: / }));
    await user.click(await screen.findByRole('option', { name: 'Won' }));
    await waitFor(() => {
      expect(writesTo(':close')).toHaveLength(1);
    });
    expect(writesTo(':close')[0]?.body).toMatchObject({ outcome: 'won' });
  });

  describe('closing from the stage select', () => {
    const pick = async (stage: string) => {
      const user = userEvent.setup();
      await open('/crm?peek=C-1');
      const drawer = within(await drawerOf('Kestrel Robotics'));
      await user.click(await drawer.findByRole('button', { name: /^Stage: / }));
      await user.click(await screen.findByRole('option', { name: stage }));
      return user;
    };

    it('Lost asks for a reason: entering one sends it with :close', async () => {
      const user = await pick('Lost');
      const dialog = await screen.findByRole('dialog', { name: /Why was Kestrel Robotics lost/ });
      expect(writesTo(':close')).toHaveLength(0);
      await user.type(within(dialog).getByLabelText('Reason'), 'Went with a rival');
      await user.click(within(dialog).getByRole('button', { name: 'Mark as lost' }));
      await waitFor(() => {
        expect(writesTo(':close')).toHaveLength(1);
      });
      expect(writesTo(':close')[0]?.body).toMatchObject({
        outcome: 'lost',
        reason: 'Went with a rival',
      });
    });

    it('Lost can skip the reason', async () => {
      const user = await pick('Lost');
      const dialog = await screen.findByRole('dialog', { name: /Why was Kestrel Robotics lost/ });
      await user.click(within(dialog).getByRole('button', { name: 'Skip' }));
      await waitFor(() => {
        expect(writesTo(':close')).toHaveLength(1);
      });
      expect(writesTo(':close')[0]?.body).not.toHaveProperty('reason');
    });

    it.each([
      ['Complete', 'complete'],
      ['Keep open', 'keep'],
    ] as const)('Won with a next action: %s sends next_actions=%s', async (label, sent) => {
      const deal = dealOf('C-1');
      deal.next_action = {
        kind: 'follow_up',
        due: '2026-11-01',
        suggested: false,
        task_key: 'T-499',
      };
      const user = await pick('Won');
      const dialog = await screen.findByRole('dialog', { name: /Mark Kestrel Robotics as won/ });
      expect(writesTo(':close')).toHaveLength(0);
      await user.click(within(dialog).getByRole('button', { name: label }));
      await waitFor(() => {
        expect(writesTo(':close')).toHaveLength(1);
      });
      expect(writesTo(':close')[0]?.body).toEqual({ outcome: 'won', next_actions: sent });
    });
  });

  it('a 409 on reopen names the other open deal and offers to open it', async () => {
    const user = userEvent.setup();
    const lost = mockCrm.deals.find((d) => d.stage === 'lost');
    if (!lost) throw new Error('no lost deal');
    // The company already has an open deal again (a sibling lane opened it).
    mockCrm.deals.push({
      ...dealOf('C-1'),
      key: 'D-99',
      number: 99,
      id: '0192f3d0-0000-7000-8000-000000000099',
      company: lost.company,
      stage: 'inbound',
      status: 'open',
    });
    const { router } = await open(`/crm?peek=${lost.key}`);
    const drawer = within(await drawerOf('Orbital Freight'));
    await user.click(await drawer.findByRole('button', { name: 'Reopen' }));
    await user.click(await screen.findByRole('menuitem', { name: /Demo/ }));
    const alert = await drawer.findByRole('alert');
    expect(alert).toHaveTextContent(/already has an open deal/i);
    await user.click(within(alert).getByRole('link', { name: 'Open it' }));
    await waitFor(() => {
      expect(router.state.location.search.peek).toBe('D-99');
    });
  });
});
