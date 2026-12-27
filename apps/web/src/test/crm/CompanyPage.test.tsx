import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockCrm } from '@/mocks/crm';
import { defineModule } from '@/shell/sdk';
import { open, setupCrmWorld, signIn, writesTo } from './harness';

const WEB = defineModule({
  id: 'web',
  label: 'Web',
  icon: 'web',
  basePath: '/web',
  nav: { placement: 'top', order: 90 },
});

setupCrmWorld();

/** An item as the timeline read returns it (the mock's record carries one more field, `group`). */
function addItem(n: number, over: Record<string, unknown> = {}): void {
  mockCrm.timeline.push({
    id: `0192f3c0-0000-7000-8700-${String(n).padStart(12, '0')}`,
    company: 'C-1',
    deal: 'D-1',
    kind: 'task.created',
    occurred_at: `2026-10-${String(10 + (n % 8)).padStart(2, '0')}T${String(8 + (n % 10)).padStart(2, '0')}:00:00.000Z`,
    payload: { title: `Extra task ${String(n)}` },
    source_module: 'tasks',
    subject_ref: null,
    group: 'task',
    ...over,
  } as never);
}

const timeline = async () => within(await screen.findByRole('region', { name: 'Timeline' }));
const rows = (view: { queryAllByRole: (role: string) => HTMLElement[] }): HTMLElement[] =>
  view.queryAllByRole('listitem');
describe('Company page (S4)', { timeout: 20_000 }, () => {
  it('shows the drawer sections at page width and the timeline, with names only', async () => {
    await open('/crm/companies/C-1');
    expect(await screen.findByRole('heading', { name: 'Kestrel Robotics' })).toBeVisible();
    for (const name of ['Profile', 'Contacts', 'Meetings', 'Tasks and notes', 'Timeline'])
      expect(await screen.findByRole('heading', { name })).toBeVisible();
    expect(await screen.findByRole('button', { name: 'Stage: Inbound' })).toBeVisible();
    expect(
      within(screen.getByRole('navigation', { name: 'Breadcrumb' })).getByRole('link', {
        name: 'Companies',
      }),
    ).toHaveAttribute('href', '/crm/companies');
  });

  describe('the header and the properties (CG2)', () => {
    const seedList = (keys: string[], id = 'seed') => {
      window.sessionStorage.setItem(
        `wrapt.crm.context.${id}`,
        JSON.stringify({ keys, layout: 'board', label: 'Pipeline' }),
      );
    };

    it('has the breadcrumb Companies, key and name, and the properties in the aside', async () => {
      await open('/crm/companies/C-1');
      const crumb = within(await screen.findByRole('navigation', { name: 'Breadcrumb' }));
      expect(crumb.getByText('C-1')).toBeVisible();
      expect(crumb.getByText('Kestrel Robotics')).toHaveAttribute('aria-current', 'page');
      const aside = within(screen.getByRole('complementary', { name: 'Company properties' }));
      expect(await aside.findByRole('button', { name: 'Stage: Inbound' })).toBeVisible();
      expect(aside.getByRole('button', { name: /^Owner: / })).toBeVisible();
      expect(aside.getByRole('button', { name: /^Next action: / })).toBeVisible();
      expect(aside.getByRole('button', { name: /^Website: / })).toBeVisible();
      expect(aside.getByText('Signup from /pricing')).toBeVisible();
      expect(screen.getByRole('heading', { name: 'Properties' })).toBeVisible();
    });

    it('shows no position without a list context', async () => {
      await open('/crm/companies/C-1');
      await screen.findByRole('heading', { name: 'Kestrel Robotics' });
      expect(screen.queryByRole('button', { name: 'Next company' })).toBeNull();
      expect(screen.queryByText(/ \/ \d+$/)).toBeNull();
    });

    it('shows "n / total" and steps through the list with the arrows, keeping the context', async () => {
      const user = userEvent.setup();
      seedList(['C-1', 'C-2', 'C-4']);
      const { router } = await open('/crm/companies/C-2?ctx=seed');
      expect(await screen.findByLabelText('Company 2 of 3')).toHaveTextContent('2 / 3');
      await user.click(screen.getByRole('button', { name: 'Next company' }));
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/crm/companies/C-4');
      });
      expect(router.state.location.search).toMatchObject({ ctx: 'seed' });
      expect(await screen.findByLabelText('Company 3 of 3')).toBeVisible();
      expect(screen.getByRole('button', { name: 'Next company' })).toBeDisabled();
      await user.click(screen.getByRole('button', { name: 'Previous company' }));
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/crm/companies/C-2');
      });
    });

    it('J and K step through the list on the page', async () => {
      const user = userEvent.setup();
      seedList(['C-1', 'C-2', 'C-4']);
      const { router } = await open('/crm/companies/C-2?ctx=seed');
      await screen.findByLabelText('Company 2 of 3');
      await user.keyboard('j');
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/crm/companies/C-4');
      });
      await screen.findByLabelText('Company 3 of 3');
      await user.keyboard('k');
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/crm/companies/C-2');
      });
    });

    it('finds a deal page by its company when the list holds the company key', async () => {
      seedList(['C-1', 'C-2']);
      const deal = mockCrm.deals.find((d) => d.company === 'C-2');
      if (!deal) throw new Error('no deal');
      await open(`/crm/deals/${deal.key}?ctx=seed`);
      expect(await screen.findByLabelText('Company 2 of 2')).toBeVisible();
    });

    it('claims the list the drawer was opened from, when its "Open full page" leads here', async () => {
      const user = userEvent.setup();
      const { router } = await open('/crm');
      await screen.findByRole('group', { name: 'Kestrel Robotics' });
      await user.keyboard('j');
      await user.keyboard('{Enter}');
      const dialog = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
      await user.click(await dialog.findByRole('link', { name: 'Open full page' }));
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/crm/companies/C-1');
      });
      expect(await screen.findByLabelText(/^Company 1 of \d+$/)).toBeVisible();
      expect(router.state.location.search).toHaveProperty('ctx');
    });

    it('a name link in the Companies list, opened with Shift, leads to a page that knows the list', async () => {
      const user = userEvent.setup();
      const { router } = await open('/crm/companies');
      const [list] = await screen.findAllByRole('table');
      if (!list) throw new Error('no list');
      // A plain click opens the peek; Shift-click is the full page (SHL-FR-20).
      const link = await within(list).findByRole('link', { name: 'Kestrel Robotics' });
      await user.keyboard('{Shift>}');
      await user.click(link);
      await user.keyboard('{/Shift}');
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/crm/companies/C-1');
      });
      expect(await screen.findByLabelText(/^Company \d+ of \d+$/)).toBeVisible();
    });

    it('keeps the Properties in the mockup place: sticky aside, first on narrow screens', async () => {
      await open('/crm/companies/C-1');
      const aside = await screen.findByRole('complementary', { name: 'Company properties' });
      expect(aside).toHaveClass(
        'sticky',
        'top-[76px]',
        'max-[900px]:static',
        'max-[900px]:order-first',
      );
      expect(aside.parentElement).toHaveClass('max-[900px]:grid-cols-[minmax(0,1fr)]');
    });

    it('has Copy link and Copy key in the menu, and Merge into… for an admin', async () => {
      const user = userEvent.setup();
      await open('/crm/companies/C-1');
      await user.click(await screen.findByRole('button', { name: 'Company actions' }));
      expect(await screen.findByRole('menuitem', { name: 'Copy link' })).toBeVisible();
      expect(screen.getByRole('menuitem', { name: 'Copy key' })).toBeVisible();
      expect(screen.getByRole('menuitem', { name: 'Merge into…' })).toBeVisible();
    });

    it('the S key opens the stage picker, A the owner picker, N the next-action picker', async () => {
      const user = userEvent.setup();
      await open('/crm/companies/C-1');
      await screen.findByRole('button', { name: 'Stage: Inbound' });
      await user.keyboard('s');
      expect(await screen.findByRole('dialog', { name: 'Stage' })).toBeVisible();
      await user.keyboard('{Escape}');
      await waitFor(() => {
        expect(screen.queryByRole('dialog', { name: 'Stage' })).toBeNull();
      });
      await user.keyboard('a');
      expect(await screen.findByRole('dialog', { name: 'Owner' })).toBeVisible();
    });

    it('renames the company from the large title', async () => {
      const user = userEvent.setup();
      await open('/crm/companies/C-1');
      await user.click(await screen.findByRole('button', { name: 'Kestrel Robotics' }));
      const field = await screen.findByRole('textbox', { name: 'Company name' });
      await user.clear(field);
      await user.type(field, 'Kestrel Aerospace{Enter}');
      await waitFor(() => {
        expect(writesTo('/companies/C-1')).toHaveLength(1);
      });
      expect(writesTo('/companies/C-1')[0]?.body).toMatchObject({ name: 'Kestrel Aerospace' });
    });
  });

  describe('the timeline', () => {
    it('lists newest first with the backend kinds in words and a day', async () => {
      await open('/crm/companies/C-1');
      const view = await timeline();
      await waitFor(() => {
        expect(rows(view).length).toBeGreaterThanOrEqual(4);
      });
      expect(view.getByText('Company created')).toBeVisible();
      expect(view.getByText('Moved from Inbound to Inbound')).toBeVisible();
      expect(view.getByText('Meeting held')).toBeVisible();
      expect(view.getByText('Task created')).toBeVisible();
    });

    it('names the stages and the people a change names, never their ids', async () => {
      addItem(1, {
        kind: 'crm.stage_changed',
        group: 'crm',
        source_module: 'crm',
        subject_ref: 'D-1',
        occurred_at: '2026-10-25T10:00:00.000Z',
        payload: { deal: 'D-1', from_stage: 'contacted', to_stage: 'demo' },
      });
      addItem(2, {
        kind: 'crm.closed',
        group: 'crm',
        source_module: 'crm',
        subject_ref: 'D-1',
        occurred_at: '2026-10-24T10:00:00.000Z',
        payload: { deal: 'D-1', outcome: 'lost', reason: 'No budget this year' },
      });
      await open('/crm/companies/C-1');
      const view = await timeline();
      expect(await view.findByText('Moved from Contacted to Demo')).toBeVisible();
      expect(view.getByText(/Closed as Lost/).closest('li')).toHaveTextContent(
        'No budget this year',
      );
    });

    it('has a chip per kind group; choosing one narrows the list, and All clears it', async () => {
      const user = userEvent.setup();
      await open('/crm/companies/C-1');
      const view = await timeline();
      await view.findByText('Meeting held');
      const kinds = view.getByRole('group', { name: 'Timeline kinds' });
      for (const name of ['All', 'CRM', 'Meetings', 'Tasks', 'Notes'])
        expect(within(kinds).getByRole('button', { name })).toBeVisible();
      expect(within(kinds).getByRole('button', { name: 'All' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
      await user.click(within(kinds).getByRole('button', { name: 'Meetings' }));
      await waitFor(() => {
        expect(view.queryByText('Company created')).toBeNull();
      });
      expect(view.getByText('Meeting held')).toBeVisible();
      expect(within(kinds).getByRole('button', { name: 'Meetings' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
      await user.click(within(kinds).getByRole('button', { name: 'Tasks' }));
      expect(await view.findByText('Task created')).toBeVisible();
      expect(view.getByText('Meeting held')).toBeVisible();
      await user.click(within(kinds).getByRole('button', { name: 'All' }));
      expect(await view.findByText('Company created')).toBeVisible();
    });

    it('says how many items the viewer cannot read', async () => {
      await open('/crm/companies/C-1');
      const view = await timeline();
      expect(await view.findByText('1 item hidden')).toBeVisible();
    });

    it('says nothing about hidden items when there are none', async () => {
      await open('/crm/companies/C-2');
      const view = await timeline();
      await view.findByText('Company created');
      expect(view.queryByText(/hidden/)).toBeNull();
    });

    it('shows a private meeting the viewer attended as "Private meeting" with its day, no title', async () => {
      addItem(3, {
        kind: 'meeting.held',
        group: 'meeting',
        source_module: 'meetings',
        subject_ref: 'M-44',
        occurred_at: '2026-10-26T10:00:00.000Z',
        payload: { private: true, title: 'Private meeting' },
      });
      await open('/crm/companies/C-1');
      const view = await timeline();
      const row = (await view.findByText('Private meeting')).closest('li');
      expect(row).not.toBeNull();
      expect(row).toHaveTextContent('Oct 26');
      expect(row).not.toHaveTextContent('Kestrel Robotics: call');
    });

    it('loads more by cursor and keeps what was loaded', async () => {
      const user = userEvent.setup();
      for (let n = 10; n < 40; n += 1) addItem(n);
      await open('/crm/companies/C-1');
      const view = await timeline();
      await waitFor(() => {
        expect(rows(view)).toHaveLength(20);
      });
      await user.click(view.getByRole('button', { name: 'Load more' }));
      await waitFor(() => {
        expect(rows(view).length).toBeGreaterThan(20);
      });
      expect(view.getByText('Company created')).toBeVisible();
      expect(view.queryByRole('button', { name: 'Load more' })).toBeNull();
      expect(rows(view)).toHaveLength(34);
    });
  });

  describe('/crm/deals/D-n', () => {
    it('shows the deal company with that deal selected, and keeps the address', async () => {
      const lost = mockCrm.deals.find((d) => d.stage === 'lost');
      if (!lost) throw new Error('no lost deal');
      const { router } = await open(`/crm/deals/${lost.key}`);
      expect(await screen.findByRole('heading', { name: 'Orbital Freight' })).toBeVisible();
      const outcome = await screen.findByRole('status', { name: 'Deal outcome' });
      expect(outcome).toHaveTextContent(/^Lost on/);
      expect(await screen.findByRole('button', { name: 'Stage: Lost' })).toBeVisible();
      expect(router.state.location.pathname).toBe(`/crm/deals/${lost.key}`);
    });

    it('close, reload, open the closed card by its deal, reopen it', async () => {
      const user = userEvent.setup();
      const first = await open('/crm?peek=C-1');
      const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
      await user.click(await drawer.findByRole('button', { name: /^Stage: / }));
      await user.click(await screen.findByRole('option', { name: 'Won' }));
      await user.click(await screen.findByRole('button', { name: 'Keep open' }));
      await waitFor(() => {
        expect(writesTo(':close')).toHaveLength(1);
      });
      first.unmount();
      // A reload: a new app over the same server state, opening the closed card.
      const { router } = await open('/crm?peek=D-1');
      const again = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
      expect(await again.findByRole('status', { name: 'Deal outcome' })).toHaveTextContent(/^Won/);
      expect(router.state.location.search.peek).toBe('D-1');
      await user.click(again.getByRole('button', { name: 'Reopen' }));
      await user.click(await screen.findByRole('menuitem', { name: /Reopen in Demo/ }));
      await waitFor(() => {
        expect(writesTo(':reopen')).toHaveLength(1);
      });
      expect(writesTo(':reopen')[0]?.body).toEqual({ stage: 'demo' });
      expect(await again.findByText(/Demo since/)).toBeVisible();
    });

    it('the full page of a closed deal reopens it as well', async () => {
      const user = userEvent.setup();
      const lost = mockCrm.deals.find((d) => d.stage === 'lost');
      if (!lost) throw new Error('no lost deal');
      await open(`/crm/deals/${lost.key}`);
      await user.click(await screen.findByRole('button', { name: 'Reopen' }));
      await user.click(await screen.findByRole('menuitem', { name: /Reopen in Pilot/ }));
      await waitFor(() => {
        expect(writesTo(':reopen')[0]?.body).toEqual({ stage: 'pilot' });
      });
    });
  });

  it('says so when the company does not exist', async () => {
    await open('/crm/companies/C-999');
    expect(await screen.findByRole('alert')).toHaveTextContent(/could not be loaded|not found/i);
  });
});

describe('Person page (S4)', { timeout: 20_000 }, () => {
  it('shows the name, the emails, the companies as chips with the title, and the last meeting', async () => {
    await open('/crm/people/P-1');
    expect(await screen.findByRole('heading', { name: 'Jonas Weber' })).toBeVisible();
    expect(await screen.findByText('jonas@kestrel-robotics.example')).toHaveClass('font-mono');
    const companies = within(await screen.findByRole('region', { name: 'Companies' }));
    expect(await companies.findByText('Kestrel Robotics')).toBeVisible();
    expect(companies.getByText('Head of Engineering')).toBeVisible();
    const last = within(screen.getByRole('region', { name: 'Last meeting' }));
    expect(last.getByText('Oct 15')).toBeVisible();
  });

  it('shows the address as the API masks it for a viewer without the class', async () => {
    await open('/crm/people/P-1', { user: 1 });
    expect(await screen.findByRole('heading', { name: 'Jonas Weber' })).toBeVisible();
    expect(await screen.findByText('j•••@kestrel-robotics.example')).toBeVisible();
    expect(screen.queryByText('jonas@kestrel-robotics.example')).toBeNull();
  });

  it('links a company to its page', async () => {
    await open('/crm/people/P-1');
    const link = await screen.findByRole('link', { name: /Kestrel Robotics/ });
    expect(link).toHaveAttribute('href', '/r/C-1');
  });

  it('says so when the person does not exist', async () => {
    await open('/crm/people/P-999');
    expect(await screen.findByRole('alert')).toBeVisible();
  });

  describe('signal kinds (P-D4)', () => {
    const SIG_TEXT = 'Kestrel Robotics visited the pricing page 4 times';
    const addSignalItems = (): void => {
      addItem(60, {
        kind: 'web.day',
        group: 'web',
        source_module: 'web',
        occurred_at: '2026-10-27T09:00:00.000Z',
        payload: {},
        text: SIG_TEXT,
        evidence: {
          module: 'web',
          label: 'Web analytics',
          target: '/web/companies/C-1?date=2026-10-27',
        },
      });
      addItem(61, {
        kind: 'product.week',
        group: 'product',
        source_module: 'product',
        occurred_at: '2026-10-26T09:00:00.000Z',
        payload: {},
        text: '12 weekly active users on the workspace',
      });
      addItem(62, {
        kind: 'revenue.movement',
        group: 'revenue',
        source_module: 'revenue',
        occurred_at: '2026-10-25T09:00:00.000Z',
        payload: {},
        text: 'Expansion +$1,500 MRR',
      });
    };

    it('has chips for Signals, Web, Product, Revenue and A/B, sent to the API as kind groups', async () => {
      const user = userEvent.setup();
      addSignalItems();
      await open('/crm/companies/C-1');
      const view = await timeline();
      const kinds = view.getByRole('group', { name: 'Timeline kinds' });
      for (const name of ['Signals', 'Web', 'Product', 'Revenue', 'A/B'])
        expect(within(kinds).getByRole('button', { name })).toBeVisible();
      await user.click(within(kinds).getByRole('button', { name: 'Web' }));
      expect(await view.findByText(SIG_TEXT)).toBeVisible();
      await waitFor(() => {
        expect(view.queryByText('Company created')).toBeNull();
      });
      expect(view.queryByText('12 weekly active users on the workspace')).toBeNull();
      await user.click(within(kinds).getByRole('button', { name: 'Product' }));
      expect(await view.findByText('12 weekly active users on the workspace')).toBeVisible();
    });

    it('renders the server text with the source icon, linking the evidence when its module is enabled', async () => {
      addSignalItems();
      // `/web` is a route of the app; `/web/companies/...` is not one yet (next test).
      for (const item of mockCrm.timeline) {
        const evidence = (item as { evidence?: { target: string } }).evidence;
        if (evidence) evidence.target = '/web?date=2026-10-27';
      }
      await open('/crm/companies/C-1', { user: 0 }, [WEB]);
      const view = await timeline();
      const row = (await view.findByText(SIG_TEXT)).closest('li');
      expect(row).not.toBeNull();
      expect(within(row as HTMLElement).getByRole('link', { name: SIG_TEXT })).toHaveAttribute(
        'href',
        '/web?date=2026-10-27',
      );
      expect(row?.querySelector('svg')).not.toBeNull();
      expect(row).toHaveTextContent('Oct 27');
      // Without evidence the text is plain.
      const plain = (await view.findByText('12 weekly active users on the workspace')).closest(
        'li',
      );
      expect(within(plain as HTMLElement).queryByRole('link')).toBeNull();
    });

    it('keeps the evidence text plain when its module is enabled but the target is no route of the app', async () => {
      addSignalItems();
      await open('/crm/companies/C-1', { user: 0 }, [WEB]);
      const view = await timeline();
      await view.findByText(SIG_TEXT);
      expect(view.queryByRole('link', { name: SIG_TEXT })).toBeNull();
    });

    it('keeps the evidence text plain when its module is not enabled', async () => {
      addSignalItems();
      await open('/crm/companies/C-1');
      const view = await timeline();
      await view.findByText(SIG_TEXT);
      expect(view.queryByRole('link', { name: SIG_TEXT })).toBeNull();
    });

    it('shows revenue rows to holders of the revenue class', async () => {
      addSignalItems();
      await open('/crm/companies/C-1');
      const view = await timeline();
      expect(await view.findByText('Expansion +$1,500 MRR')).toBeVisible();
    });

    it('counts revenue rows in the hidden count for everyone else', async () => {
      signIn(1);
      addSignalItems();
      await open('/crm/companies/C-1', { user: 1 });
      const view = await timeline();
      await view.findByText(SIG_TEXT);
      expect(view.queryByText('Expansion +$1,500 MRR')).toBeNull();
      // The private meeting of the fixture and the revenue row.
      expect(await view.findByText('2 items hidden')).toBeVisible();
    });
  });
  describe('the email.sent item (ADR-0110)', () => {
    const addEmail = (n: number, payload: Record<string, unknown>): void => {
      addItem(n, {
        kind: 'email.sent',
        group: 'email',
        source_module: 'outreach',
        occurred_at: '2026-10-26T10:00:00.000Z',
        payload,
      });
    };

    it('shows the subject, the sender (not the viewer), who it went to and where it started', async () => {
      addEmail(1, {
        sender: { user_key: 'tom', name: 'Tom Becker' },
        subject: 'Kestrel Robotics: next steps',
        to_names: ['Jonas Weber'],
        cc_names: ['Lea Moreau'],
        source: { kind: 'loop_run', ref: 'L-9', label: 'run #14' },
      });
      await open('/crm/companies/C-1', { user: 0 });
      const view = await timeline();
      const row = (await view.findByText('Kestrel Robotics: next steps')).closest('li');
      expect(row).not.toBeNull();
      const text = row?.textContent ?? '';
      expect(text).toContain('email.sent');
      expect(text).toContain('Tom Becker to Jonas Weber, cc Lea Moreau');
      expect(text).toContain('Drafted by Loop run');
      expect(row?.querySelector('svg')).not.toBeNull();
    });

    it('says only who sent it and when for a redacted item', async () => {
      addEmail(2, { sender: { user_key: 'tom', name: 'Tom Becker' }, redacted: true });
      await open('/crm/companies/C-1', { user: 0 });
      const view = await timeline();
      const row = (await view.findByText(/Email sent by Tom Becker, /)).closest('li');
      expect(row?.textContent).not.toContain('email.sent');
      expect(row?.textContent).not.toContain(' to ');
    });

    it('has no Email chip: the server shows email.sent in the unfiltered timeline only', async () => {
      addEmail(3, {
        sender: { user_key: 'tom', name: 'Tom Becker' },
        subject: 'Hello again',
        to_names: ['Jonas Weber'],
        cc_names: [],
        source: { kind: 'hand' },
      });
      await open('/crm/companies/C-1', { user: 0 });
      const view = await timeline();
      expect(await view.findByText('Hello again')).toBeVisible();
      const kinds = view.getByRole('group', { name: 'Timeline kinds' });
      expect(within(kinds).queryByRole('button', { name: 'Email' })).toBeNull();
    });
  });
});
