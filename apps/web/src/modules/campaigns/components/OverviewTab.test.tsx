import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  MARCUS,
  makeFunnel,
  makeGoal,
  makeMeasurement,
  makeSpend,
  makeWorld,
  problem,
  renderPage,
  serveWorld,
  spendSummary,
  type World,
} from './page-test-kit';
import { installServer, makeCampaign, notify, requestsTo, viewer } from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./page-test-kit');
  return kit.pageSdkMock(await importOriginal<Record<string, unknown>>());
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
});

const BASE = '/api/v1/campaigns/MC-1';
const usd = (amount_minor: number) => ({ amount_minor, currency: 'USD' });
const eur = (amount_minor: number) => ({ amount_minor, currency: 'EUR' });

function open(world: World, write?: Parameters<typeof serveWorld>[1]) {
  serveWorld(world, write);
  return renderPage(() => <CampaignPage campaignKey="MC-1" />);
}
const withCampaign = (over = {}, rest: Partial<World> = {}): World =>
  makeWorld({ campaign: makeCampaign('MC-1', { name: 'Dev-tool bloggers', ...over }), ...rest });

describe('Description', () => {
  it('shows the saved Markdown, or says there is none', async () => {
    open(withCampaign({ description: { markdown: 'Reach dev-tool bloggers with guest posts.' } }));
    expect(
      await screen.findByText('Reach dev-tool bloggers with guest posts.'),
    ).toBeInTheDocument();
    cleanup();
    open(withCampaign());
    expect(await screen.findByText('No description yet.')).toBeInTheDocument();
  });

  it('saves through PATCH { description: { markdown } } and shows the saved text', async () => {
    const world = withCampaign({ description: { markdown: 'Old text' }, version: 5 });
    open(world, (request) => {
      if (request.method !== 'PATCH') return undefined;
      const body = request.body as { description: { markdown: string } };
      world.campaign = { ...world.campaign, description: body.description, version: 6 };
      return { body: world.campaign };
    });
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Edit description' }));
    const editor = screen.getByRole('textbox', { name: 'Description' });
    expect(editor).toHaveValue('Old text');
    await user.clear(editor);
    await user.type(editor, 'New plan for the quarter');
    await user.click(screen.getByRole('button', { name: 'Save description' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', BASE)).toHaveLength(1);
    });
    expect(requestsTo('PATCH', BASE)[0]?.body).toEqual({
      description: { markdown: 'New plan for the quarter' },
    });
    expect(await screen.findByText('New plan for the quarter')).toBeInTheDocument();
    expect(screen.queryByRole('textbox', { name: 'Description' })).toBeNull();
  });

  it('clears the description when the text is emptied', async () => {
    open(withCampaign({ description: { markdown: 'Old text' } }));
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Edit description' }));
    await user.clear(screen.getByRole('textbox', { name: 'Description' }));
    await user.click(screen.getByRole('button', { name: 'Save description' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', BASE)).toHaveLength(1);
    });
    expect(requestsTo('PATCH', BASE)[0]?.body).toEqual({ description: null });
  });

  it('Cancel leaves without saving', async () => {
    open(withCampaign({ description: { markdown: 'Old text' } }));
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Edit description' }));
    await user.type(screen.getByRole('textbox', { name: 'Description' }), ' more');
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByRole('textbox', { name: 'Description' })).toBeNull();
    expect(requestsTo('PATCH', BASE)).toHaveLength(0);
  });

  it('a reader cannot edit it', async () => {
    viewer.role = 'member';
    viewer.id = 'u-zed';
    open(withCampaign({ description: { markdown: 'Old text' } }));
    await screen.findByText('Old text');
    expect(screen.queryByRole('button', { name: 'Edit description' })).toBeNull();
  });

  it('keeps the editor open and shows the toast on a 403', async () => {
    open(withCampaign({ description: { markdown: 'Old text' } }), (r) =>
      r.method === 'PATCH' ? problem(403, 'forbidden') : undefined,
    );
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Edit description' }));
    await user.click(screen.getByRole('button', { name: 'Save description' }));
    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith({
        title: 'You can view this campaign but not change it.',
      });
    });
    expect(screen.getByRole('textbox', { name: 'Description' })).toBeInTheDocument();
  });
});

describe('Goal panel', () => {
  const panel = () => screen.findByRole('region', { name: 'Goal' });

  it('shows the goal as set: metric, target, direction, due date, window and who set it', async () => {
    const goal = makeGoal();
    open(withCampaign({ goal }, { goals: [goal] }));
    const p = within(await panel());
    expect(p.getByText('Signups')).toBeInTheDocument();
    expect(p.getByText('60')).toBeInTheDocument();
    expect(p.getByText('Higher is better')).toBeInTheDocument();
    expect(p.getByText(/due Dec 18/)).toBeInTheDocument();
    expect(p.getByText('Primary window 90 days')).toBeInTheDocument();
    expect(p.getByText('Set by Sofia Reyes')).toBeInTheDocument();
  });

  it('does not say progress arrives later, and shows no figure for an unmeasured goal', async () => {
    const goal = makeGoal();
    open(
      withCampaign(
        { goal },
        {
          goals: [goal],
          measurement: makeMeasurement({
            goal: {
              current: null,
              direction: 'up',
              due_date: '2026-12-18',
              label: null,
              lookback_days: 30,
              metric_key: 'MET-3',
              metric_name: 'Signups',
              metric_version: 1,
              model: 'first',
              state: 'unmeasured',
              target: 60,
              unmeasured_reason: 'not_launched',
              window_days: 90,
            },
          }),
        },
      ),
    );
    const p = within(await panel());
    expect(
      await p.findByText('Not measured yet: the campaign has not launched.'),
    ).toBeInTheDocument();
    expect(p.queryByText(/arrive with measurement/)).toBeNull();
    expect(p.queryByRole('meter')).toBeNull();
    expect(p.queryByText(/%/)).toBeNull();
    expect(p.queryByText(/of 60/)).toBeNull();
  });

  it('says there is no goal yet', async () => {
    open(withCampaign());
    expect(
      within(await panel()).getByText('No goal set yet. Set one with Edit.'),
    ).toBeInTheDocument();
  });

  it('lists the earlier goals with who changed them and why', async () => {
    const v2 = makeGoal({
      version: 2,
      target: 80,
      set_by: MARCUS,
      set_at: '2026-10-21T10:00:00Z',
      reason: 'Partner dropped out',
    });
    const v1 = makeGoal({ version: 1, target: 60 });
    open(withCampaign({ goal: v2 }, { goals: [v2, v1] }));
    const history = within(await screen.findByRole('list', { name: 'Goal history' }));
    const item = history.getByRole('listitem');
    expect(item).toHaveTextContent(/Previous goal: Signups, 60 by Dec 18/);
    expect(item).toHaveTextContent('Changed Oct 21 by Marcus Chen: Partner dropped out');
  });

  it('shows no history for a single goal', async () => {
    const goal = makeGoal();
    open(withCampaign({ goal }, { goals: [goal] }));
    await panel();
    expect(screen.queryByRole('list', { name: 'Goal history' })).toBeNull();
  });
});

describe('Measurement panels', () => {
  it('the Overview has the goal, the pacing chart and the funnel panels in that order', async () => {
    open(withCampaign());
    const names = (await screen.findAllByRole('region')).map((r) => r.getAttribute('aria-label'));
    const wanted = ['Goal', 'Cumulative result vs pacing', 'Funnel', 'Spend'];
    expect(names.filter((n) => n !== null && wanted.includes(n))).toEqual(wanted);
  });

  it('shows the funnel read and the coverage line', async () => {
    open(
      withCampaign(
        {},
        {
          funnel: makeFunnel({
            stages: [
              {
                amount: null,
                available: true,
                cost_per: null,
                cost_reason: null,
                count: 400,
                key: 'reach',
                unavailable_reason: null,
              },
            ],
          }),
          measurement: makeMeasurement({
            coverage: {
              events: { all_conversions: 0, by_consented: 0 },
              label: 'coverage unknown',
              persons: {
                attributed_elsewhere: 0,
                attributed_here: 0,
                converted_no_tracked_touch: 0,
              },
              reconcilable: false,
            },
          }),
        },
      ),
    );
    const funnel = within(await screen.findByRole('region', { name: 'Funnel' }));
    expect(await funnel.findByText('400')).toBeInTheDocument();
    expect(await screen.findByText(/Coverage: coverage unknown\./)).toBeInTheDocument();
  });
});

describe('Spend panel', () => {
  const panel = async () => within(await screen.findByRole('region', { name: 'Spend' }));

  it('with no entries says "No spend entered" and prints no zero and no table', async () => {
    open(withCampaign());
    const p = await panel();
    expect(await p.findByText('No spend entered.')).toBeInTheDocument();
    expect(p.getAllByText('No spend entered').length).toBeGreaterThan(0);
    expect(p.queryByText(/0\b/)).toBeNull();
    expect(p.queryByRole('table')).toBeNull();
  });

  it('shows the single total, the burn against the plan and the entries', async () => {
    open(
      withCampaign(
        {},
        {
          spend: [
            makeSpend('s1', usd(30000), { date: '2026-10-12', channel: 'LinkedIn' }),
            makeSpend('s2', usd(12000), {
              date: '2026-10-13',
              channel: 'Reddit',
              note: 'Retargeting',
            }),
          ],
        },
      ),
    );
    const p = await panel();
    expect((await p.findAllByText('$420')).length).toBeGreaterThan(0);
    const burn = within(p.getByRole('list', { name: 'Burn against the plan' }));
    expect(burn.getAllByRole('listitem')).toHaveLength(1);
    expect(burn.getByRole('listitem')).toHaveTextContent('$420 of $2,500 (17%)');
    const rows = p.getAllByRole('row').slice(1);
    expect(rows).toHaveLength(2);
    expect(within(rows[1] as HTMLElement).getByText('Retargeting')).toBeInTheDocument();
    expect(within(rows[0] as HTMLElement).getByText('Sofia Reyes')).toBeInTheDocument();
  });

  it('shows a euro company total with its own currency, and a note for rows left out', async () => {
    const world = withCampaign(
      { budget_planned: eur(100000) },
      { spend: [makeSpend('s1', eur(25000))], currency: 'EUR' },
    );
    open(world, (request) =>
      request.method === 'GET' && request.path === `${BASE}/spend`
        ? { body: { ...spendSummary(world), other_currency_rows: 2 } }
        : undefined,
    );
    const p = await panel();
    expect((await p.findAllByText('€250')).length).toBeGreaterThan(0);
    expect(p.getByRole('list', { name: 'Burn against the plan' })).toHaveTextContent(
      '€250 of €1,000 (25%)',
    );
    expect(p.getByRole('note')).toHaveTextContent(
      '2 rows are in another currency and left out of the total.',
    );
  });

  it('adds an entry, and the panel refreshes with it (R2)', async () => {
    const world = withCampaign();
    open(world, (request) => {
      if (request.method !== 'POST' || request.path !== `${BASE}/spend`) return undefined;
      const body = request.body as { amount: { amount_minor: number; currency: string } };
      world.spend.push(makeSpend('s9', body.amount, { channel: 'X', note: 'boost' }));
      return { status: 201, body: world.spend[0] };
    });
    const user = userEvent.setup();
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Add spend' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add spend' }));
    await dialog.findByText('USD');
    await user.type(dialog.getByLabelText('Amount'), '150.50');
    await user.type(dialog.getByLabelText('Channel'), 'X');
    await user.type(dialog.getByLabelText('Note'), 'boost');
    await user.click(dialog.getByRole('button', { name: 'Add spend' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/spend`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/spend`)[0]?.body).toEqual({
      date: expect.stringMatching(/^\d{4}-\d{2}-\d{2}$/) as string,
      amount: { amount_minor: 15050, currency: 'USD' },
      channel: 'X',
      note: 'boost',
    });
    await waitFor(() => {
      expect(p.getAllByRole('row')).toHaveLength(2);
    });
    expect(
      within(p.getAllByRole('row')[1] as HTMLElement).getByText('$150.50'),
    ).toBeInTheDocument();
    expect(p.queryByText('No spend entered.')).toBeNull();
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });

  it('refuses an amount of zero or none, sending nothing', async () => {
    open(withCampaign());
    const user = userEvent.setup();
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Add spend' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add spend' }));
    await dialog.findByText('USD');
    await user.click(dialog.getByRole('button', { name: 'Add spend' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent('Enter an amount above zero.');
    expect(requestsTo('POST', `${BASE}/spend`)).toHaveLength(0);
  });

  it('edits an entry with the changed fields and its version, and shows its history', async () => {
    const entry = makeSpend('s1', usd(30000), {
      version: 3,
      history: [
        {
          at: '2026-10-13T09:00:00Z',
          by: MARCUS,
          from: { amount: usd(25000) },
          to: { amount: usd(30000) },
        },
      ],
    });
    const world = withCampaign({}, { spend: [entry] });
    open(world, (request) => {
      if (request.method !== 'PATCH' || !request.path.includes('/spend/')) return undefined;
      const body = request.body as { amount: { amount_minor: number; currency: string } };
      world.spend[0] = { ...entry, amount: body.amount, version: 4 };
      return { body: world.spend[0] };
    });
    const user = userEvent.setup();
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Edit spend of $300 on Oct 12' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Edit spend' }));
    await dialog.findByText('USD');
    expect(dialog.getByLabelText('Amount')).toHaveValue(300);
    expect(dialog.getByRole('region', { name: 'Spend history' })).toHaveTextContent(
      'Oct 13, Marcus Chen: Amount: $250 → $300',
    );
    const amount = dialog.getByLabelText('Amount');
    await user.clear(amount);
    await user.type(amount, '350');
    await user.click(dialog.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', `${BASE}/spend/s1`)).toHaveLength(1);
    });
    expect(requestsTo('PATCH', `${BASE}/spend/s1`)[0]?.body).toEqual({ amount: usd(35000) });
    expect(
      await p.findByRole('button', { name: 'Edit spend of $350 on Oct 12' }),
    ).toBeInTheDocument();
  });

  it('a note edit of an entry in another currency sends the note only, and keeps its currency', async () => {
    const entry = makeSpend('s1', eur(30000), { version: 2, note: 'Old' });
    const world = withCampaign({}, { spend: [entry] });
    open(world, (request) => {
      if (request.method !== 'PATCH' || !request.path.includes('/spend/')) return undefined;
      return { body: { ...entry, version: 3 } };
    });
    const user = userEvent.setup();
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Edit spend of €300 on Oct 12' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Edit spend' }));
    expect(await dialog.findByText('EUR')).toBeInTheDocument();
    const note = dialog.getByLabelText('Note');
    await user.clear(note);
    await user.type(note, 'New');
    await user.click(dialog.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', `${BASE}/spend/s1`)).toHaveLength(1);
    });
    expect(requestsTo('PATCH', `${BASE}/spend/s1`)[0]?.body).toEqual({ note: 'New' });
  });

  it('correcting the amount of an entry in another currency sends it in the company currency', async () => {
    const entry = makeSpend('s1', eur(30000), { version: 2 });
    const world = withCampaign({}, { spend: [entry] });
    open(world, (request) => {
      if (request.method !== 'PATCH' || !request.path.includes('/spend/')) return undefined;
      return { body: { ...entry, amount: usd(31000), version: 3 } };
    });
    const user = userEvent.setup();
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Edit spend of €300 on Oct 12' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Edit spend' }));
    expect(await dialog.findByText('EUR')).toBeInTheDocument();
    const amount = dialog.getByLabelText('Amount');
    await user.clear(amount);
    await user.type(amount, '310');
    expect(dialog.getByText('USD')).toBeInTheDocument();
    await user.click(dialog.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', `${BASE}/spend/s1`)).toHaveLength(1);
    });
    expect(requestsTo('PATCH', `${BASE}/spend/s1`)[0]?.body).toEqual({ amount: usd(31000) });
  });

  it('deletes an entry after a confirmation, and the panel returns to "No spend entered"', async () => {
    const world = withCampaign({}, { spend: [makeSpend('s1', usd(30000))] });
    open(world, (request) => {
      if (request.method !== 'DELETE') return undefined;
      world.spend = [];
      return { body: {} };
    });
    const user = userEvent.setup();
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Delete spend of $300 on Oct 12' }));
    expect(requestsTo('DELETE', `${BASE}/spend/s1`)).toHaveLength(0);
    expect(p.getByText('Delete this entry?')).toBeInTheDocument();
    await user.click(p.getByRole('button', { name: 'Confirm delete of $300 on Oct 12' }));
    await waitFor(() => {
      expect(requestsTo('DELETE', `${BASE}/spend/s1`)).toHaveLength(1);
    });
    expect(await p.findByText('No spend entered.')).toBeInTheDocument();
  });

  it('keeping an entry at the confirmation sends nothing', async () => {
    open(withCampaign({}, { spend: [makeSpend('s1', usd(30000))] }));
    const user = userEvent.setup();
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Delete spend of $300 on Oct 12' }));
    await user.click(p.getByRole('button', { name: 'Keep' }));
    expect(requestsTo('DELETE', `${BASE}/spend/s1`)).toHaveLength(0);
    expect(p.queryByText('Delete this entry?')).toBeNull();
  });

  it('a reader sees the entries without Add, Edit or Delete', async () => {
    viewer.role = 'member';
    viewer.id = 'u-zed';
    open(withCampaign({}, { spend: [makeSpend('s1', usd(30000))] }));
    const p = await panel();
    expect(await p.findByRole('table')).toBeInTheDocument();
    expect(p.queryByRole('button')).toBeNull();
  });

  it('shows the read-only toast when the server refuses the write', async () => {
    open(withCampaign(), (r) =>
      r.method === 'POST' && r.path.endsWith('/spend') ? problem(403, 'forbidden') : undefined,
    );
    const user = userEvent.setup();
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Add spend' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add spend' }));
    await dialog.findByText('USD');
    await user.type(dialog.getByLabelText('Amount'), '10');
    await user.click(dialog.getByRole('button', { name: 'Add spend' }));
    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith({
        title: 'You can view this campaign but not change it.',
      });
    });
  });

  it('shows the company currency as a fixed unit with no currency choice, and sends it', async () => {
    const world = withCampaign({ budget_planned: eur(100000) }, { currency: 'EUR' });
    open(world);
    const user = userEvent.setup();
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Add spend' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add spend' }));
    expect(await dialog.findByText('EUR')).toBeInTheDocument();
    expect(dialog.queryByLabelText('Currency')).toBeNull();
    // The channel input has a datalist, so it is a combobox itself; only a currency one is refused.
    expect(dialog.queryByRole('combobox', { name: /currency/i })).toBeNull();
    await user.type(dialog.getByLabelText('Amount'), '80');
    await user.click(dialog.getByRole('button', { name: 'Add spend' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/spend`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/spend`)[0]?.body).toMatchObject({ amount: eur(8000) });
  });

  it('keeps submit off with a retry hint while the currency is unknown, then recovers', async () => {
    const world = withCampaign({}, { currency: 'EUR', currencyFails: true });
    open(world);
    const user = userEvent.setup();
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Add spend' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add spend' }));
    expect(await dialog.findByText(/company currency is not known yet/)).toBeInTheDocument();
    expect(dialog.queryByText('USD')).toBeNull();
    await user.type(dialog.getByLabelText('Amount'), '80');
    expect(dialog.getByRole('button', { name: 'Add spend' })).toBeDisabled();
    world.currencyFails = false;
    await user.click(dialog.getByRole('button', { name: 'Try again' }));
    expect(await dialog.findByText('EUR')).toBeInTheDocument();
    await waitFor(() => {
      expect(dialog.getByRole('button', { name: 'Add spend' })).toBeEnabled();
    });
    expect(dialog.queryByText(/company currency is not known yet/)).toBeNull();
    expect(requestsTo('POST', `${BASE}/spend`)).toHaveLength(0);
  });

  it('shows a currency mismatch inline, on the amount', async () => {
    open(withCampaign(), (r) =>
      r.method === 'POST' && r.path.endsWith('/spend')
        ? problem(422, 'campaigns.currency_mismatch')
        : undefined,
    );
    const user = userEvent.setup();
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Add spend' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add spend' }));
    await dialog.findByText('USD');
    await user.type(dialog.getByLabelText('Amount'), '10');
    await user.click(dialog.getByRole('button', { name: 'Add spend' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(
      'This amount is not in the company currency. Use USD',
    );
    expect(dialog.getByLabelText('Amount')).toHaveAttribute('aria-invalid', 'true');
  });
});
