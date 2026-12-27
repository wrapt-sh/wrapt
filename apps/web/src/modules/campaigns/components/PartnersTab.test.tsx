import {
  cleanup,
  screen,
  waitFor,
  within,
  type BoundFunctions,
  type queries,
} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Campaign } from '../types';
import {
  composeProps,
  mailDraft,
  makeFeedback,
  makeLink,
  makePartner,
  makeWorld,
  problem,
  renderPage,
  serveWorld,
  SOFIA,
  type World,
} from './page-test-kit';
import { installServer, lastSearch, makeCampaign, requestsTo, viewer } from './test-kit';

// The install state of Tasks and Mail (PL7): the SDK hook answers from the test.
const plugins = vi.hoisted(() => ({ tasks: true, mail: true }));
vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./page-test-kit');
  return {
    ...kit.pageSdkMock(await importOriginal<Record<string, unknown>>()),
    usePluginEnabled: (plugin: string) =>
      plugin === 'tasks' ? plugins.tasks : plugin === 'mail' ? plugins.mail : true,
  };
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@wrapt/editor', async () => (await import('./page-test-kit')).editorMock());

const { CampaignPage } = await import('./CampaignPage');

installServer();
afterEach(() => {
  cleanup();
  viewer.id = 'u-sofia';
  plugins.tasks = true;
  plugins.mail = true;
});

const BASE = '/api/v1/campaigns/MC-1';
const DAY = 86_400_000;
const isoIn = (days: number): string =>
  new Date(Date.now() + days * DAY).toISOString().slice(0, 10);

/** Three fictional partners: researching-to-replied, access granted with a link, and a review. */
function partnerWorld(over: Partial<World> = {}, campaign: Partial<Campaign> = {}): World {
  const aisha = makePartner('p-1', 'Aisha Khan', { stage: 'contacted' });
  const ben = makePartner('p-2', 'Ben Okoye', {
    outlet: 'Devstack Weekly',
    stage: 'access_granted',
    access: {
      kind: 'trial',
      length_days: 60,
      workspace: 'devstack-trial',
      note: '',
      granted_at: '2026-10-01',
      expires_at: '2099-01-01',
    },
    deliverables: [
      {
        id: 'd-1',
        kind: 'review',
        title: 'Honest review',
        status: 'planned',
        url: null,
        due: null,
        published_on: null,
      },
    ],
    link: { code: 'ben', url: 'https://acme.example/pricing?utm_content=ben' },
    traffic: { visits: 1180, signups: null, data_through: null },
    leads: 3,
    cost: [{ amount_minor: 60000, currency: 'USD' }],
  });
  const chloe = makePartner('p-3', 'Chloe Lund', {
    outlet: 'Ship Log',
    stage: 'replied',
    access_proposal: { proposal_key: 'PC-7', review_url: '/inbox/PC-7' },
  });
  return makeWorld({
    campaign: makeCampaign('MC-1', { name: 'Dev-tool bloggers', ...campaign }),
    partners: [aisha, ben, chloe],
    ...over,
  });
}

type Write = NonNullable<Parameters<typeof serveWorld>[1]>;

function open(world: World, write?: Write) {
  serveWorld(world, withPeople(write));
  return renderPage(() => <CampaignPage campaignKey="MC-1" search={{ tab: 'partners' }} />);
}

const CRM_PEOPLE = [
  {
    id: 'id-p-9',
    key: 'P-9',
    full_name: 'Dana Ortiz',
    company: { key: 'C-1', name: 'Commit Notes' },
  },
  {
    id: 'id-p-10',
    key: 'P-10',
    full_name: 'Dario Vega',
    company: { key: 'C-2', name: 'Rust Notes' },
  },
  { id: 'id-p-1', key: 'P-1', full_name: 'Mia Berg', company: null },
];

/**
 * The CRM people search the picker calls (`GET /people?q=`), over the page's own server. A test's
 * own handler is asked first, so it can override the answer (for example to fail the search).
 * Matches are by the start of a name word, as a search box would.
 */
const withPeople =
  (next?: Write): Write =>
  (request, world) => {
    const own = next?.(request, world);
    if (own) return own;
    if (request.method === 'GET' && request.path === '/api/v1/people') {
      const q = (request.params.get('q') ?? '').toLowerCase();
      const items = CRM_PEOPLE.filter((p) =>
        p.full_name
          .toLowerCase()
          .split(' ')
          .some((word) => word.startsWith(q)),
      );
      return { body: { items, next_cursor: null } };
    }
    return undefined;
  };

async function pickPerson(
  user: ReturnType<typeof userEvent.setup>,
  dialog: BoundFunctions<typeof queries>,
  search: string,
  name: string,
): Promise<void> {
  await user.type(dialog.getByRole('combobox', { name: 'CRM person' }), search);
  await user.click(await dialog.findByRole('option', { name: new RegExp(name) }));
}

const column = async (name: string) => within(await screen.findByRole('region', { name }));
const detail = async (name: string) =>
  within(await screen.findByRole('region', { name: `Partner ${name}` }));

describe('Partners board', () => {
  it('has seven columns with counts and each partner in the right one', async () => {
    open(partnerWorld());
    const names = [
      'Researching',
      'Contacted',
      'Replied',
      'Access granted',
      'Review published',
      'Followed up',
      'Declined',
    ];
    for (const name of names) await screen.findByRole('region', { name });
    expect((await column('Contacted')).getByRole('button', { name: /Aisha Khan/ })).toBeVisible();
    expect((await column('Replied')).getByRole('button', { name: /Chloe Lund/ })).toBeVisible();
    const granted = await column('Access granted');
    expect(granted.getByRole('button', { name: /Ben Okoye/ })).toBeVisible();
    expect(granted.getByText('1')).toBeInTheDocument();
    expect((await column('Researching')).getByText('0')).toBeInTheDocument();
    expect((await column('Declined')).queryByRole('button')).toBeNull();
  });

  it('shows name, outlet, what we gave and traffic on the card, never a made-up sign-up count', async () => {
    open(partnerWorld());
    const card = (await column('Access granted')).getByRole('button', { name: /Ben Okoye/ });
    expect(card).toHaveTextContent('Devstack Weekly');
    expect(card).toHaveTextContent('Gave: 60-day trial, expires Jan 1');
    expect(card).toHaveTextContent('1,180 visits');
    expect(card).toHaveTextContent('Sign-ups: not available yet');
    expect(card).not.toHaveTextContent(/\b0 sign-ups/);
  });

  it('selects the first partner, and the clicked one after that', async () => {
    open(partnerWorld());
    const first = await detail('Aisha Khan');
    expect(first.getByText('What we gave')).toBeInTheDocument();
    const user = userEvent.setup();
    const ben = (await column('Access granted')).getByRole('button', { name: /Ben Okoye/ });
    expect(ben).toHaveAttribute('aria-pressed', 'false');
    await user.click(ben);
    const panel = await detail('Ben Okoye');
    expect(ben).toHaveAttribute('aria-pressed', 'true');
    expect(panel.getByText('https://commitnotes.example')).toBeInTheDocument();
    expect(panel.getByText('Honest review')).toBeInTheDocument();
    expect(panel.getByText(/1,180 visits/)).toHaveTextContent('Sign-ups: not available yet');
    expect(panel.getByText(/1,180 visits/)).toHaveTextContent('3 leads');
    expect(panel.getByText('$600')).toBeInTheDocument();
    expect(panel.getByText('https://acme.example/pricing?utm_content=ben')).toBeInTheDocument();
    expect(panel.queryByRole('button', { name: 'Create tracked link' })).toBeNull();
  });

  it('shows the partner count on the tab', async () => {
    open(partnerWorld());
    const nav = within(await screen.findByRole('navigation', { name: 'Campaign sections' }));
    expect(await nav.findByRole('button', { name: 'Partners 3' })).toBeInTheDocument();
  });
});

describe('Partners table', () => {
  it('lists a row per partner with the columns of CMP-FR-33', async () => {
    open(partnerWorld());
    const user = userEvent.setup();
    await screen.findByRole('region', { name: 'Contacted' });
    await user.click(screen.getByRole('button', { name: 'Table' }));
    const table = within(await screen.findByRole('table', { name: 'Partners table' }));
    for (const head of [
      'Partner',
      'Outlet',
      'Stage',
      'Gave',
      'Got',
      'Cost',
      'Visits',
      'Leads',
      'Access expires',
    ])
      expect(table.getByRole('columnheader', { name: head })).toBeInTheDocument();
    const row = within(table.getByRole('row', { name: /Ben Okoye/ }));
    expect(row.getByText('Devstack Weekly')).toBeInTheDocument();
    expect(row.getByText('Access granted')).toBeInTheDocument();
    expect(row.getByText('60-day trial, expires Jan 1')).toBeInTheDocument();
    expect(row.getByText('Review promised')).toBeInTheDocument();
    expect(row.getByText('$600')).toBeInTheDocument();
    expect(row.getByText('1,180')).toBeInTheDocument();
    expect(row.getByText('3')).toBeInTheDocument();
    expect(screen.queryByRole('region', { name: 'Contacted' })).toBeNull();
    await user.click(table.getByRole('button', { name: 'Chloe Lund' }));
    expect(await detail('Chloe Lund')).toBeTruthy();
    await user.click(screen.getByRole('button', { name: 'Board' }));
    expect(await screen.findByRole('region', { name: 'Contacted' })).toBeInTheDocument();
  });
});

describe('Add partner', () => {
  const added =
    (world: World, name: string): Write =>
    (request) => {
      if (request.method !== 'POST' || request.path !== `${BASE}/partners`) return undefined;
      const body = request.body as { outlet: string };
      const created = makePartner('p-9', name, { outlet: body.outlet, stage: 'researching' });
      world.partners.push(created);
      return { status: 201, body: created };
    };

  it('adds an existing CRM person picked by name (submits her key) and selects the new partner', async () => {
    const world = partnerWorld();
    open(world, added(world, 'Dana Ortiz'));
    const user = userEvent.setup();
    await screen.findByRole('region', { name: 'Contacted' });
    await user.click(screen.getByRole('button', { name: 'Add partner' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add partner' }));
    expect(dialog.queryByPlaceholderText('P-12')).toBeNull();
    expect(dialog.queryByText(/key of a person/i)).toBeNull();
    await pickPerson(user, dialog, 'Dana', 'Dana Ortiz');
    expect(dialog.getByRole('combobox', { name: 'CRM person' })).toHaveValue('Dana Ortiz');
    await user.type(dialog.getByRole('textbox', { name: 'Outlet' }), 'Indie Dev Log');
    await user.click(dialog.getByRole('button', { name: 'Add partner' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/partners`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/partners`)[0]?.body).toEqual({
      person_key: 'P-9',
      outlet: 'Indie Dev Log',
      stage: 'researching',
    });
    expect(await detail('Dana Ortiz')).toBeTruthy();
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('is a real combobox: arrows move, Enter picks, the company is secondary text', async () => {
    open(partnerWorld());
    const user = userEvent.setup();
    await screen.findByRole('region', { name: 'Contacted' });
    await user.click(screen.getByRole('button', { name: 'Add partner' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add partner' }));
    const box = dialog.getByRole('combobox', { name: 'CRM person' });
    expect(box).toHaveAttribute('aria-autocomplete', 'list');
    await user.type(box, 'D');
    const results = within(await dialog.findByRole('listbox', { name: 'CRM person results' }));
    const options = await results.findAllByRole('option');
    expect(options.map((o) => o.textContent)).toEqual([
      expect.stringContaining('Dana Ortiz'),
      expect.stringContaining('Dario Vega'),
    ]);
    expect(options[0]).toHaveTextContent('Commit Notes');
    expect(dialog.queryByText('P-9')).toBeNull();
    await user.keyboard('{ArrowDown}{Enter}');
    expect(box).toHaveValue('Dario Vega');
  });

  it('says when the person search fails and recovers on retry', async () => {
    let failing = true;
    open(partnerWorld(), (request) =>
      failing && request.method === 'GET' && request.path === '/api/v1/people'
        ? problem(500, 'internal')
        : undefined,
    );
    const user = userEvent.setup();
    await screen.findByRole('region', { name: 'Contacted' });
    await user.click(screen.getByRole('button', { name: 'Add partner' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add partner' }));
    await user.type(dialog.getByRole('combobox', { name: 'CRM person' }), 'Dana');
    expect(await dialog.findByText('The search failed.')).toBeVisible();
    failing = false;
    await user.click(dialog.getByRole('button', { name: 'Retry' }));
    expect(await dialog.findByRole('option', { name: /Dana Ortiz/ })).toBeVisible();
  });

  it('adds a new person by name and email', async () => {
    const world = partnerWorld();
    open(world, added(world, 'Eli Novak'));
    const user = userEvent.setup();
    await screen.findByRole('region', { name: 'Contacted' });
    await user.click(screen.getByRole('button', { name: 'Add partner' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add partner' }));
    await user.click(dialog.getByRole('button', { name: 'New person' }));
    await user.type(dialog.getByRole('textbox', { name: 'Full name' }), 'Eli Novak');
    await user.type(dialog.getByRole('textbox', { name: 'Email (optional)' }), 'eli@mail.example');
    await user.type(dialog.getByRole('textbox', { name: 'Outlet' }), 'Rust Notes');
    await user.type(
      dialog.getByRole('textbox', { name: 'Outlet address' }),
      'https://rustnotes.example',
    );
    await user.selectOptions(dialog.getByRole('combobox', { name: 'Stage' }), 'Contacted');
    await user.click(dialog.getByRole('button', { name: 'Add partner' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/partners`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/partners`)[0]?.body).toEqual({
      new_person: { full_name: 'Eli Novak', email: 'eli@mail.example' },
      outlet: 'Rust Notes',
      outlet_url: 'https://rustnotes.example',
      stage: 'contacted',
    });
  });

  it('retries with the same Idempotency-Key, and a new dialog gets a new one', async () => {
    const world = partnerWorld();
    let failNext = true;
    const create = added(world, 'Dana Ortiz');
    open(world, (request, current) => {
      if (request.method === 'POST' && request.path === `${BASE}/partners` && failNext) {
        failNext = false;
        return problem(500, 'internal');
      }
      return create(request, current);
    });
    const user = userEvent.setup();
    await screen.findByRole('region', { name: 'Contacted' });
    await user.click(screen.getByRole('button', { name: 'Add partner' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add partner' }));
    await pickPerson(user, dialog, 'Dana', 'Dana Ortiz');
    await user.type(dialog.getByRole('textbox', { name: 'Outlet' }), 'Indie Dev Log');
    await user.click(dialog.getByRole('button', { name: 'Add partner' }));
    await dialog.findByRole('alert');
    await user.click(dialog.getByRole('button', { name: 'Add partner' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/partners`)).toHaveLength(2);
    });
    const [first, second] = requestsTo('POST', `${BASE}/partners`);
    const key = first?.headers.get('Idempotency-Key');
    expect(key).toBeTruthy();
    expect(second?.headers.get('Idempotency-Key')).toBe(key);
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });

    await user.click(screen.getByRole('button', { name: 'Add partner' }));
    const next = within(await screen.findByRole('dialog', { name: 'Add partner' }));
    await pickPerson(user, next, 'Dario', 'Dario Vega');
    await user.type(next.getByRole('textbox', { name: 'Outlet' }), 'Another Log');
    await user.click(next.getByRole('button', { name: 'Add partner' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/partners`)).toHaveLength(3);
    });
    expect(requestsTo('POST', `${BASE}/partners`)[2]?.headers.get('Idempotency-Key')).not.toBe(key);
  });

  it('asks for the person and the outlet before sending anything', async () => {
    open(partnerWorld());
    const user = userEvent.setup();
    await screen.findByRole('region', { name: 'Contacted' });
    await user.click(screen.getByRole('button', { name: 'Add partner' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add partner' }));
    await user.click(dialog.getByRole('button', { name: 'Add partner' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent('Choose the CRM person');
    expect(requestsTo('POST', `${BASE}/partners`)).toHaveLength(0);
  });

  it('shows the server refusal of a duplicate partner', async () => {
    open(partnerWorld(), (request) =>
      request.method === 'POST' && request.path === `${BASE}/partners`
        ? problem(409, 'campaigns.partner_exists')
        : undefined,
    );
    const user = userEvent.setup();
    await screen.findByRole('region', { name: 'Contacted' });
    await user.click(screen.getByRole('button', { name: 'Add partner' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add partner' }));
    await pickPerson(user, dialog, 'Mia', 'Mia Berg');
    await user.type(dialog.getByRole('textbox', { name: 'Outlet' }), 'Commit Notes');
    await user.click(dialog.getByRole('button', { name: 'Add partner' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(
      'This person is already a partner in this campaign.',
    );
  });
});

describe('Partner actions', () => {
  it('records trial access, then the partner shows in Access granted', async () => {
    const world = partnerWorld();
    open(world, (request) => {
      if (request.method !== 'POST' || request.path !== `${BASE}/partners/p-1:recordAccess`)
        return undefined;
      const b = request.body as { kind: 'trial'; granted_at: string; length_days: number };
      const aisha = world.partners[0];
      if (aisha)
        world.partners[0] = {
          ...aisha,
          stage: 'access_granted',
          version: 2,
          access: {
            kind: b.kind,
            length_days: b.length_days,
            workspace: 'commitnotes-trial',
            note: '',
            granted_at: b.granted_at,
            expires_at: '2099-02-01',
          },
        };
      return { body: world.partners[0] };
    });
    const user = userEvent.setup();
    const panel = await detail('Aisha Khan');
    await user.click(panel.getByRole('button', { name: 'Record trial access' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Record trial access' }));
    await user.type(dialog.getByRole('spinbutton', { name: 'Length (days)' }), '60');
    await user.type(dialog.getByRole('textbox', { name: 'Workspace' }), 'commitnotes-trial');
    await user.click(dialog.getByRole('button', { name: 'Record access' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/partners/p-1:recordAccess`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/partners/p-1:recordAccess`)[0]?.body).toMatchObject({
      kind: 'trial',
      length_days: 60,
      workspace: 'commitnotes-trial',
      granted_at: expect.stringMatching(/^\d{4}-\d{2}-\d{2}$/) as string,
    });
    const granted = await column('Access granted');
    await waitFor(() => {
      expect(granted.getByRole('button', { name: /Aisha Khan/ })).toBeVisible();
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(
      (await detail('Aisha Khan')).queryByRole('button', { name: 'Record trial access' }),
    ).toBeNull();
  });

  it('moves the stage with the select', async () => {
    const world = partnerWorld();
    open(world, (request) => {
      if (request.method !== 'POST' || request.path !== `${BASE}/partners/p-1:move`)
        return undefined;
      const aisha = world.partners[0];
      if (aisha) world.partners[0] = { ...aisha, stage: 'replied', version: 2 };
      return { body: world.partners[0] };
    });
    const user = userEvent.setup();
    const panel = await detail('Aisha Khan');
    await user.selectOptions(panel.getByRole('combobox', { name: 'Move stage' }), 'Replied');
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/partners/p-1:move`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/partners/p-1:move`)[0]?.body).toEqual({ stage: 'replied' });
    await waitFor(async () => {
      expect((await column('Replied')).getByRole('button', { name: /Aisha Khan/ })).toBeVisible();
    });
  });

  it('shows why a move was refused', async () => {
    open(partnerWorld(), (request) =>
      request.method === 'POST' && request.path === `${BASE}/partners/p-1:move`
        ? problem(422, 'campaigns.partner_stage_needs_access')
        : undefined,
    );
    const user = userEvent.setup();
    const panel = await detail('Aisha Khan');
    await user.selectOptions(panel.getByRole('combobox', { name: 'Move stage' }), 'Access granted');
    expect(await panel.findByRole('alert')).toHaveTextContent(
      'Record the access first: Access granted needs a trial or plan on record.',
    );
  });

  it('edits deliverables and reach with its source', async () => {
    open(partnerWorld());
    const user = userEvent.setup();
    const panel = await detail('Aisha Khan');
    await user.click(panel.getByRole('button', { name: 'Edit deliverables and reach' }));
    const dialog = within(
      await screen.findByRole('dialog', { name: 'Edit deliverables and reach' }),
    );
    await user.click(dialog.getByRole('button', { name: 'Add deliverable' }));
    await user.type(dialog.getByRole('textbox', { name: 'Deliverable 1 title' }), 'Launch post');
    await user.type(dialog.getByRole('spinbutton', { name: 'Reach (people)' }), '12400');
    await user.click(dialog.getByRole('button', { name: 'Save' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(
      'Say where the reach number comes from.',
    );
    await user.type(
      dialog.getByRole('textbox', { name: 'Where the number comes from' }),
      'Newsletter dashboard',
    );
    await user.click(dialog.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', `${BASE}/partners/p-1`)).toHaveLength(1);
    });
    expect(requestsTo('PATCH', `${BASE}/partners/p-1`)[0]?.body).toMatchObject({
      deliverables: [{ kind: 'review', title: 'Launch post', status: 'planned' }],
      reach: { audience: 12400, source: 'Newsletter dashboard' },
    });
  });

  it('creates the tracked link when the partner has none', async () => {
    const world = partnerWorld();
    open(world, (request) =>
      request.method === 'POST' && request.path === `${BASE}/partners/p-1:createLink`
        ? {
            status: 201,
            body: { partner: world.partners[0], link: makeLink('aisha'), warnings: [] },
          }
        : undefined,
    );
    const user = userEvent.setup();
    const panel = await detail('Aisha Khan');
    await user.click(panel.getByRole('button', { name: 'Create tracked link' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Create tracked link' }));
    await user.type(
      dialog.getByRole('textbox', { name: 'Destination address' }),
      'https://acme.example/pricing',
    );
    await user.click(dialog.getByRole('button', { name: 'Create link' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/partners/p-1:createLink`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/partners/p-1:createLink`)[0]?.body).toEqual({
      destination_url: 'https://acme.example/pricing',
    });
  });

  it('deletes a partner after a confirmation', async () => {
    const world = partnerWorld();
    open(world, (request) => {
      if (request.method !== 'DELETE' || request.path !== `${BASE}/partners/p-1`) return undefined;
      world.partners = world.partners.filter((p) => p.id !== 'p-1');
      return { body: {} };
    });
    const user = userEvent.setup();
    const panel = await detail('Aisha Khan');
    await user.click(panel.getByRole('button', { name: 'Delete partner' }));
    expect(requestsTo('DELETE', `${BASE}/partners/p-1`)).toHaveLength(0);
    await user.click(panel.getByRole('button', { name: 'Delete' }));
    await waitFor(() => {
      expect(requestsTo('DELETE', `${BASE}/partners/p-1`)).toHaveLength(1);
    });
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Partner Aisha Khan' })).toBeNull();
    });
    // The selection falls back to the first partner left.
    expect(await detail('Ben Okoye')).toBeTruthy();
  });
});

describe('Feedback', () => {
  const withFeedback = (): World =>
    partnerWorld({
      partnerFeedback: {
        'p-1': [
          makeFeedback('f-2', 'Import was slow', { source: 'call' }),
          makeFeedback('f-1', 'Wants dark mode'),
        ],
      },
    });
  const rows = async () =>
    within(await screen.findByRole('list', { name: 'Partner feedback' })).getAllByRole('listitem');

  it('adds feedback and lists it with its source', async () => {
    const world = withFeedback();
    open(world, (request) => {
      if (request.method !== 'POST' || request.path !== `${BASE}/partners/p-1/feedback`)
        return undefined;
      const b = request.body as { quote: string; source?: string };
      const item = makeFeedback('f-3', b.quote, { source: b.source ?? '' });
      world.partnerFeedback['p-1'] = [item, ...(world.partnerFeedback['p-1'] ?? [])];
      return { status: 201, body: item };
    });
    const user = userEvent.setup();
    await rows();
    await user.type(screen.getByRole('textbox', { name: 'Feedback quote' }), 'Love the export');
    await user.type(screen.getByRole('textbox', { name: 'Feedback source' }), 'email');
    await user.click(screen.getByRole('button', { name: 'Add feedback' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/partners/p-1/feedback`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/partners/p-1/feedback`)[0]?.body).toEqual({
      quote: 'Love the export',
      source: 'email',
    });
    await waitFor(async () => {
      expect(await rows()).toHaveLength(3);
    });
    expect((await rows())[0]).toHaveTextContent('Love the export · email');
    expect(screen.getByRole('textbox', { name: 'Feedback quote' })).toHaveValue('');
  });

  it('offers no Create task and shows a linked task as plain text while Tasks is not enabled (PL7)', async () => {
    plugins.tasks = false;
    const world = withFeedback();
    world.partnerFeedback['p-1'] = (world.partnerFeedback['p-1'] ?? []).map((f) =>
      f.id === 'f-1' ? { ...f, task_key: 'T-55' } : f,
    );
    open(world);
    const list = within(await screen.findByRole('list', { name: 'Partner feedback' }));
    expect(list.queryByRole('button', { name: 'Create task' })).toBeNull();
    expect(list.queryByRole('link')).toBeNull();
    expect(list.getByText('T-55')).toBeInTheDocument();
    expect(document.querySelector('ul[aria-label="Partner feedback"] [data-chip]')).toBeNull();
  });

  it('turns "Create task" into the task chip', async () => {
    const world = withFeedback();
    open(world, (request) => {
      if (request.method !== 'POST' || request.path !== `${BASE}/partners/p-1/feedback/f-2:toTask`)
        return undefined;
      world.partnerFeedback['p-1'] = (world.partnerFeedback['p-1'] ?? []).map((f) =>
        f.id === 'f-2' ? { ...f, task_key: 'T-55' } : f,
      );
      return { body: world.partnerFeedback['p-1'][0] };
    });
    const user = userEvent.setup();
    const first = within((await rows())[0] as HTMLElement);
    await user.click(first.getByRole('button', { name: 'Create task' }));
    await waitFor(async () => {
      expect(within((await rows())[0] as HTMLElement).getByText('T-55')).toBeInTheDocument();
    });
    const after = within((await rows())[0] as HTMLElement);
    expect(after.queryByRole('button', { name: 'Create task' })).toBeNull();
    // The other quote still offers it.
    expect(
      within((await rows())[1] as HTMLElement).getByRole('button', { name: 'Create task' }),
    ).toBeInTheDocument();
  });

  it('turns "Send to product feedback" into the pill', async () => {
    const world = withFeedback();
    open(world, (request) => {
      if (
        request.method !== 'POST' ||
        request.path !== `${BASE}/partners/p-1/feedback/f-2:sendToProduct`
      )
        return undefined;
      world.partnerFeedback['p-1'] = (world.partnerFeedback['p-1'] ?? []).map((f) =>
        f.id === 'f-2' ? { ...f, product_feedback: true, product_note_key: 'N-4' } : f,
      );
      return { body: world.partnerFeedback['p-1'][0] };
    });
    const user = userEvent.setup();
    const first = within((await rows())[0] as HTMLElement);
    await user.click(first.getByRole('button', { name: 'Send to product feedback' }));
    await waitFor(async () => {
      expect(
        within((await rows())[0] as HTMLElement).getByText('Sent to product feedback'),
      ).toBeInTheDocument();
    });
    expect(
      within((await rows())[0] as HTMLElement).queryByRole('button', {
        name: 'Send to product feedback',
      }),
    ).toBeNull();
  });

  it('says when the product feedback space is missing', async () => {
    open(withFeedback(), (request) =>
      request.method === 'POST' && request.path.endsWith(':sendToProduct')
        ? problem(409, 'campaigns.feedback_space_missing')
        : undefined,
    );
    const user = userEvent.setup();
    const first = within((await rows())[0] as HTMLElement);
    await user.click(first.getByRole('button', { name: 'Send to product feedback' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'The product feedback space does not exist yet.',
    );
  });

  it('says there is no feedback yet', async () => {
    open(partnerWorld());
    expect(await screen.findByText('No feedback yet.')).toBeInTheDocument();
  });
});

describe('Review and expiry', () => {
  it('flags a partner whose trial waits for review, with the banner and the link', async () => {
    open(partnerWorld());
    const user = userEvent.setup();
    const card = (await column('Replied')).getByRole('button', { name: /Chloe Lund/ });
    expect(within(card).getByText('Needs review')).toBeInTheDocument();
    await user.click(card);
    const panel = await detail('Chloe Lund');
    expect(panel.getByText(/Trial access goes to review first/)).toHaveTextContent('PC-7');
    expect(panel.getByText(/Nothing is sent until someone approves it/)).toBeInTheDocument();
    expect(panel.getByRole('link', { name: 'Open review' })).toHaveAttribute('href', '/inbox/PC-7');
    expect(panel.getByRole('button', { name: 'Waiting for review' })).toBeDisabled();
    // Nobody else has the pill.
    expect((await column('Contacted')).queryByText('Needs review')).toBeNull();
  });

  it.each([
    [-3, /The access expired on/],
    [5, /The access expires in 5 days/],
  ])('warns about an access that ends %i days from now', async (days, text) => {
    const world = partnerWorld();
    world.partners[1] = makePartner('p-2', 'Ben Okoye', {
      stage: 'access_granted',
      access: {
        kind: 'trial',
        length_days: 30,
        workspace: '',
        note: '',
        granted_at: '2026-10-01',
        expires_at: isoIn(days),
      },
    });
    open(world);
    const user = userEvent.setup();
    await user.click((await column('Access granted')).getByRole('button', { name: /Ben Okoye/ }));
    expect((await detail('Ben Okoye')).getByText(text)).toBeInTheDocument();
  });

  it('shows no expiry warning for a distant expiry', async () => {
    open(partnerWorld());
    const user = userEvent.setup();
    await user.click((await column('Access granted')).getByRole('button', { name: /Ben Okoye/ }));
    expect((await detail('Ben Okoye')).queryByText(/The access expire/)).toBeNull();
  });
});

describe('Timeline', () => {
  it('lists the history with who did it', async () => {
    open(
      partnerWorld({
        partnerEvents: {
          'p-1': [
            {
              id: 'e-2',
              kind: 'stage',
              at: '2026-10-12T09:00:00Z',
              actor: SOFIA,
              by_agent: false,
              detail: 'They replied',
              from_stage: 'researching',
              to_stage: 'contacted',
            },
          ],
        },
      }),
    );
    const timeline = within(await screen.findByRole('region', { name: 'Partner timeline' }));
    expect(
      timeline.getByText('Moved from Researching to Contacted: They replied'),
    ).toBeInTheDocument();
    expect(timeline.getByText('Sofia Reyes')).toBeInTheDocument();
    expect(timeline.getByText('Oct 12')).toBeInTheDocument();
  });
});

describe('States', () => {
  it('says what the tracker is for when there are no partners', async () => {
    open(partnerWorld({ partners: [] }));
    expect(
      await screen.findByText(
        'This campaign has no partners. The tracker is for thought leadership and partnership campaigns.',
      ),
    ).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Add partner' })).toBeInTheDocument();
    expect(screen.queryByRole('region', { name: 'Contacted' })).toBeNull();
  });

  it('shows a closed campaign with no action buttons', async () => {
    open(
      partnerWorld(
        { partnerFeedback: { 'p-1': [makeFeedback('f-1', 'Wants dark mode')] } },
        { status: 'closed', closed_at: '2026-10-30T09:00:00Z' },
      ),
    );
    const panel = await detail('Aisha Khan');
    await panel.findByText('Wants dark mode');
    for (const name of [
      'Record trial access',
      'Edit deliverables and reach',
      'Create tracked link',
      'Delete partner',
      'Create task',
      'Send to product feedback',
      'Add feedback',
    ])
      expect(screen.queryByRole('button', { name })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Add partner' })).toBeNull();
    expect(screen.queryByRole('combobox', { name: 'Move stage' })).toBeNull();
    expect(screen.queryByRole('textbox', { name: 'Feedback quote' })).toBeNull();
  });

  it('shows a reader the same without the buttons', async () => {
    viewer.role = 'member';
    viewer.id = 'u-zed';
    open(partnerWorld());
    await detail('Aisha Khan');
    expect(screen.queryByRole('button', { name: 'Add partner' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Record trial access' })).toBeNull();
  });

  it('shows a problem and a retry when the partners cannot be loaded', async () => {
    open(partnerWorld(), (request) =>
      request.method === 'GET' && request.path === `${BASE}/partners`
        ? problem(500, 'internal')
        : undefined,
    );
    await waitFor(() => {
      expect(screen.getByText('Could not load the partners.')).toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Try again' })).toBeInTheDocument();
    });
  });
});

describe('Send email from a partner (ADR-0110)', () => {
  afterEach(() => {
    viewer.role = 'admin';
    mailDraft.waiting = false;
    composeProps.mockClear();
  });

  const lastProps = () => composeProps.mock.lastCall?.[0] as Record<string, unknown>;

  it('opens the dialog for a partner with the mockup prefill and a partner source', async () => {
    open(partnerWorld());
    const panel = await detail('Aisha Khan');
    expect(screen.queryByRole('dialog', { name: 'New email' })).toBeNull();
    await userEvent.setup().click(panel.getByRole('button', { name: 'Send email' }));
    expect(screen.getByRole('dialog', { name: 'New email' })).toBeInTheDocument();
    expect(lastProps()).toMatchObject({
      open: true,
      to: [],
      srcLabel: 'From Dev-tool bloggers, partner Aisha Khan',
      ctx: 'Commit Notes',
      sourceRef: { kind: 'campaign_partner', ref: 'p-1' },
      subjectRefs: [],
    });
  });

  it('is there for a member who can read the campaign but is not on its team', async () => {
    viewer.role = 'member';
    viewer.id = 'u-zed';
    open(partnerWorld());
    const panel = await detail('Aisha Khan');
    expect(panel.getByRole('button', { name: 'Send email' })).toBeVisible();
    // The edit-gated actions stay hidden.
    expect(panel.queryByRole('button', { name: 'Record trial access' })).toBeNull();
  });

  it('is not shown to a guest', async () => {
    viewer.role = 'guest';
    open(partnerWorld());
    const panel = await detail('Aisha Khan');
    expect(panel.queryByRole('button', { name: 'Send email' })).toBeNull();
  });

  it('has no Send email button and no dialog while Mail is not enabled (PL7)', async () => {
    plugins.mail = false;
    mailDraft.waiting = true;
    open(partnerWorld());
    const panel = await detail('Aisha Khan');
    expect(panel.queryByRole('button', { name: 'Send email' })).toBeNull();
    expect(screen.queryByRole('dialog', { name: 'New email' })).toBeNull();
  });

  it('returns to the Partners tab with the clicked partner selected, and reopens a kept draft', async () => {
    mailDraft.waiting = true;
    open(partnerWorld());
    const panel = await detail('Aisha Khan');
    expect(screen.getByRole('dialog', { name: 'New email' })).toBeInTheDocument();
    expect(lastProps()['returnTo']).toMatch(/\?tab=partners&partner=p-1$/);
    expect(panel.getByRole('button', { name: 'Send email' })).toBeVisible();
  });

  it('keeps the picked partner in the URL', async () => {
    open(partnerWorld());
    await detail('Aisha Khan');
    const ben = (await column('Access granted')).getByRole('button', { name: /Ben Okoye/ });
    await userEvent.setup().click(ben);
    await detail('Ben Okoye');
    expect(lastSearch()).toMatchObject({ partner: 'p-2' });
  });

  it('shows a sent mail in the history as "Mail sent to <name>: <subject>"', async () => {
    open(
      partnerWorld({
        partnerEvents: {
          'p-1': [
            {
              id: 'e-9',
              kind: 'mail_sent',
              at: '2026-10-14T09:00:00Z',
              actor: SOFIA,
              by_agent: false,
              detail: 'Following up on your Commit Notes review',
              from_stage: null,
              to_stage: null,
            },
          ],
        },
      }),
    );
    const panel = await detail('Aisha Khan');
    expect(
      await panel.findByText('Mail sent to Aisha Khan: Following up on your Commit Notes review'),
    ).toBeVisible();
  });
});
