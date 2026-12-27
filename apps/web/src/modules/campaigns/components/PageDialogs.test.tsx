import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactElement } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ERROR_MESSAGE } from '../model';
import type { Campaign, CampaignStatus } from '../types';
import {
  makeGoal,
  makeLink,
  makeTask,
  makeWorld,
  problem,
  renderPage,
  serveWorld,
  type World,
} from './page-test-kit';
import { installServer, makeCampaign, notify, requestsTo, runAxe } from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./page-test-kit');
  return kit.pageSdkMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

const { StopDialog } = await import('./StopDialog');
const { PauseDialog } = await import('./PauseDialog');
const { ReopenDialog } = await import('./ReopenDialog');
const { EditCampaignDialog, SLUG_LOCKED_HINT } = await import('./EditCampaignDialog');

installServer();
afterEach(cleanup);

const BASE = '/api/v1/campaigns/MC-1';
const campaignOf = (status: CampaignStatus, over: Partial<Campaign> = {}): Campaign =>
  makeCampaign('MC-1', { name: 'Dev-tool bloggers', status, version: 3, ...over });

function mount(world: World, ui: (campaign: Campaign) => ReactElement) {
  serveWorld(world, (request) => (request.method === 'GET' ? undefined : { body: world.campaign }));
  return renderPage(() => ui(world.campaign));
}

const onProposed = vi.fn();

describe('Stop dialog', () => {
  const stopWorld = (
    tasks = [makeTask('T-1', 'Brief'), makeTask('T-2', 'Slides', { status: 'done' })],
  ) => makeWorld({ campaign: campaignOf('live'), tasks });
  const show = (world: World, onOpenChange = vi.fn()) => {
    mount(world, (campaign) => (
      <StopDialog campaign={campaign} open onOpenChange={onOpenChange} onProposed={onProposed} />
    ));
    return onOpenChange;
  };

  it('explains what stopping does, including that spend is not stopped for you', async () => {
    show(stopWorld());
    expect(
      await screen.findByText(/Stopping adds the Stop \+ 30 and Stop \+ 90 day readout windows/),
    ).toBeInTheDocument();
    expect(screen.getByText(/Spend is not stopped for you/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Stop campaign' })).toBeInTheDocument();
  });

  it('lists the reasons and counts the open tasks, keeping them open by default', async () => {
    show(stopWorld());
    const select = await screen.findByLabelText('Reason (required)');
    expect(
      within(select)
        .getAllByRole('option')
        .map((o) => o.textContent),
    ).toEqual([
      'Choose a reason…',
      'Goal met early',
      'Not performing',
      'Budget',
      'Out of capacity',
      'Strategy change',
      'Other',
    ]);
    expect(await screen.findByText('1 open task')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Keep them open' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  });

  it('counts several open tasks in the plural', async () => {
    show(
      stopWorld([
        makeTask('T-1', 'a'),
        makeTask('T-2', 'b'),
        makeTask('T-3', 'c', { status: 'canceled' }),
      ]),
    );
    expect(await screen.findByText('2 open tasks')).toBeInTheDocument();
  });

  it('needs a reason: nothing is sent without one', async () => {
    show(stopWorld());
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Stop campaign' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Choose a reason to stop the campaign.',
    );
    expect(requestsTo('POST', `${BASE}:stop`)).toHaveLength(0);
  });

  it('sends reason, details and open_tasks, then closes', async () => {
    const onOpenChange = show(stopWorld());
    const user = userEvent.setup();
    await user.selectOptions(await screen.findByLabelText('Reason (required)'), 'Budget');
    await user.type(screen.getByLabelText('Details'), 'CPL 4x target');
    await user.click(screen.getByRole('button', { name: 'Cancel them' }));
    await user.click(screen.getByRole('button', { name: 'Stop campaign' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}:stop`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}:stop`)[0]?.body).toEqual({
      reason: 'budget',
      note: 'CPL 4x target',
      open_tasks: 'cancel',
    });
    await waitFor(() => {
      expect(onOpenChange).toHaveBeenCalledWith(false);
    });
  });

  it('sends open_tasks keep and no note when left alone', async () => {
    show(stopWorld());
    const user = userEvent.setup();
    await user.selectOptions(await screen.findByLabelText('Reason (required)'), 'Other');
    await user.click(screen.getByRole('button', { name: 'Stop campaign' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}:stop`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}:stop`)[0]?.body).toEqual({
      reason: 'other',
      open_tasks: 'keep',
    });
  });

  it('keeps the dialog open and shows a refusal', async () => {
    const world = stopWorld();
    serveWorld(world, (r) =>
      r.method === 'POST' ? problem(409, 'campaigns.invalid_transition') : undefined,
    );
    const onOpenChange = vi.fn();
    renderPage(() => (
      <StopDialog
        campaign={world.campaign}
        open
        onOpenChange={onOpenChange}
        onProposed={onProposed}
      />
    ));
    const user = userEvent.setup();
    await user.selectOptions(await screen.findByLabelText('Reason (required)'), 'Other');
    await user.click(screen.getByRole('button', { name: 'Stop campaign' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      ERROR_MESSAGE['campaigns.invalid_transition'] ?? '',
    );
    expect(onOpenChange).not.toHaveBeenCalledWith(false);
  });

  it('shows the read-only toast on a 403', async () => {
    const world = stopWorld();
    serveWorld(world, (r) => (r.method === 'POST' ? problem(403, 'forbidden') : undefined));
    renderPage(() => (
      <StopDialog campaign={world.campaign} open onOpenChange={vi.fn()} onProposed={onProposed} />
    ));
    const user = userEvent.setup();
    await user.selectOptions(await screen.findByLabelText('Reason (required)'), 'Other');
    await user.click(screen.getByRole('button', { name: 'Stop campaign' }));
    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith({
        title: 'You can view this campaign but not change it.',
      });
    });
  });
});

describe('Pause dialog', () => {
  const show = () => {
    const world = makeWorld({ campaign: campaignOf('live') });
    mount(world, (campaign) => (
      <PauseDialog campaign={campaign} open onOpenChange={vi.fn()} onProposed={onProposed} />
    ));
  };

  it('pauses without a note', async () => {
    show();
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Pause campaign' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}:pause`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}:pause`)[0]?.body).toEqual({});
  });

  it('sends the optional note', async () => {
    show();
    const user = userEvent.setup();
    await user.type(await screen.findByLabelText('Note (optional)'), 'Waiting for the new page');
    await user.click(screen.getByRole('button', { name: 'Pause campaign' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}:pause`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}:pause`)[0]?.body).toEqual({
      note: 'Waiting for the new page',
    });
  });
});

describe('Reopen dialog', () => {
  const show = () => {
    const world = makeWorld({ campaign: campaignOf('stopped') });
    mount(world, (campaign) => (
      <ReopenDialog campaign={campaign} open onOpenChange={vi.fn()} onProposed={onProposed} />
    ));
  };

  it('cannot be submitted without a reason', async () => {
    show();
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Reopen campaign' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Give a reason to reopen the campaign.',
    );
    expect(requestsTo('POST', `${BASE}:reopen`)).toHaveLength(0);
  });

  it('sends { reason }', async () => {
    show();
    const user = userEvent.setup();
    await user.type(await screen.findByLabelText('Reason (required)'), 'Late invoice arrived');
    await user.click(screen.getByRole('button', { name: 'Reopen campaign' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}:reopen`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}:reopen`)[0]?.body).toEqual({
      reason: 'Late invoice arrived',
    });
  });
});

describe('Edit dialog', () => {
  const show = (world: World, onOpenChange = vi.fn()) => {
    mount(world, (campaign) => (
      <EditCampaignDialog
        campaign={campaign}
        open
        onOpenChange={onOpenChange}
        onProposed={onProposed}
      />
    ));
    return onOpenChange;
  };
  const patches = () => requestsTo('PATCH', BASE);
  const goals = () => requestsTo('POST', `${BASE}/goals`);

  it('starts from the campaign and saves nothing when nothing changed', async () => {
    const onOpenChange = show(
      makeWorld({ campaign: campaignOf('draft', { audience: 'Developers' }) }),
    );
    expect(await screen.findByLabelText('Name')).toHaveValue('Dev-tool bloggers');
    expect(screen.getByLabelText('Audience')).toHaveValue('Developers');
    await userEvent.setup().click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(onOpenChange).toHaveBeenCalledWith(false);
    });
    expect(patches()).toHaveLength(0);
    expect(goals()).toHaveLength(0);
  });

  it('sends only the changed fields', async () => {
    show(makeWorld({ campaign: campaignOf('draft') }));
    const user = userEvent.setup();
    const name = await screen.findByLabelText('Name');
    await user.clear(name);
    await user.type(name, 'Dev-tool bloggers 2');
    const slug = screen.getByLabelText('Slug (utm_campaign)');
    await user.clear(slug);
    await user.type(slug, 'dev-bloggers');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(patches()).toHaveLength(1);
    });
    expect(patches()[0]?.body).toEqual({ name: 'Dev-tool bloggers 2', slug: 'dev-bloggers' });
  });

  it('patches against the campaign it opened with, not a colleague’s later change', async () => {
    const world = makeWorld({ campaign: campaignOf('draft', { audience: 'Developers' }) });
    serveWorld(world, (request) =>
      request.method === 'GET' ? undefined : { body: world.campaign },
    );
    const view = renderPage(() => (
      <EditCampaignDialog
        campaign={world.campaign}
        open
        onOpenChange={vi.fn()}
        onProposed={onProposed}
      />
    ));
    const user = userEvent.setup();
    const name = await screen.findByLabelText('Name');
    // A colleague changes the audience while the dialog is open; the prop is now newer.
    view.rerender(
      <EditCampaignDialog
        campaign={{ ...world.campaign, audience: 'Analysts', version: 4 }}
        open
        onOpenChange={vi.fn()}
        onProposed={onProposed}
      />,
    );
    await user.clear(name);
    await user.type(name, 'Dev-tool bloggers 2');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(patches()).toHaveLength(1);
    });
    expect(patches()[0]?.body).toEqual({ name: 'Dev-tool bloggers 2' });
  });

  it('sends the budget, the channels and the no-tracked-link reason', async () => {
    show(makeWorld({ campaign: campaignOf('draft') }));
    const user = userEvent.setup();
    const budget = await screen.findByLabelText('Budget');
    await screen.findByText('USD');
    expect(screen.queryByLabelText('Currency')).toBeNull();
    await user.clear(budget);
    await user.type(budget, '3000');
    await user.type(screen.getByLabelText('Channels'), 'Reddit{Enter}');
    await user.type(screen.getByLabelText('No tracked link applies'), 'brand, not trackable');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(patches()).toHaveLength(1);
    });
    expect(patches()[0]?.body).toEqual({
      budget_planned: { amount_minor: 300000, currency: 'USD' },
      channels: ['LinkedIn', 'Reddit'],
      not_trackable_reason: 'brand, not trackable',
    });
  });

  it('sends the budget in the euro company currency, as a fixed unit', async () => {
    show(
      makeWorld({
        campaign: campaignOf('draft', {
          budget_planned: { amount_minor: 100000, currency: 'EUR' },
        }),
        currency: 'EUR',
      }),
    );
    const user = userEvent.setup();
    const budget = await screen.findByLabelText('Budget');
    expect(await screen.findByText('EUR')).toBeInTheDocument();
    await user.clear(budget);
    await user.type(budget, '1500');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(patches()).toHaveLength(1);
    });
    expect(patches()[0]?.body).toEqual({
      budget_planned: { amount_minor: 150000, currency: 'EUR' },
    });
  });

  it('waits for the currency only when the budget changes, and offers a retry', async () => {
    const world = makeWorld({
      campaign: campaignOf('draft'),
      currency: 'EUR',
      currencyFails: true,
    });
    show(world);
    const user = userEvent.setup();
    const budget = await screen.findByLabelText('Budget');
    // A name-only edit does not send money, so it is not held up by the missing currency.
    expect(screen.getByRole('button', { name: 'Save' })).toBeEnabled();
    expect(screen.queryByText(/company currency is not known yet/)).toBeNull();
    await user.clear(budget);
    await user.type(budget, '3000');
    expect(await screen.findByText(/company currency is not known yet/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
    world.currencyFails = false;
    await user.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText('EUR')).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Save' })).toBeEnabled();
    });
    expect(patches()).toHaveLength(0);
  });

  it('shows a currency mismatch inline, on the budget', async () => {
    const world = makeWorld({ campaign: campaignOf('draft') });
    serveWorld(world, (request) =>
      request.method === 'PATCH' ? problem(422, 'campaigns.currency_mismatch') : undefined,
    );
    renderPage(() => (
      <EditCampaignDialog
        campaign={world.campaign}
        open
        onOpenChange={vi.fn()}
        onProposed={onProposed}
      />
    ));
    const user = userEvent.setup();
    const budget = await screen.findByLabelText('Budget');
    await screen.findByText('USD');
    await user.clear(budget);
    await user.type(budget, '3000');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'This amount is not in the company currency. Use USD',
    );
    expect(budget).toHaveAttribute('aria-invalid', 'true');
  });

  it('locks the slug once the campaign has started, with the helper text', async () => {
    show(makeWorld({ campaign: campaignOf('live') }));
    const slug = await screen.findByLabelText('Slug (utm_campaign)');
    expect(slug).toBeDisabled();
    expect(screen.getByText(SLUG_LOCKED_HINT)).toBeInTheDocument();
  });

  it('locks the slug once a tracked link exists, even in draft', async () => {
    show(makeWorld({ campaign: campaignOf('draft'), links: [makeLink('mc-1-ad-d')] }));
    await waitFor(() => {
      expect(screen.getByLabelText('Slug (utm_campaign)')).toBeDisabled();
    });
  });

  it('keeps the slug editable in draft without links', async () => {
    show(makeWorld({ campaign: campaignOf('draft') }));
    expect(await screen.findByLabelText('Slug (utm_campaign)')).toBeEnabled();
    expect(screen.queryByText(SLUG_LOCKED_HINT)).toBeNull();
  });

  it('shows a slug error next to the field', async () => {
    const world = makeWorld({ campaign: campaignOf('draft') });
    serveWorld(world, (r) =>
      r.method === 'PATCH' ? problem(409, 'campaigns.slug_taken') : undefined,
    );
    renderPage(() => (
      <EditCampaignDialog
        campaign={world.campaign}
        open
        onOpenChange={vi.fn()}
        onProposed={onProposed}
      />
    ));
    const user = userEvent.setup();
    const slug = await screen.findByLabelText('Slug (utm_campaign)');
    await user.clear(slug);
    await user.type(slug, 'taken-slug');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      ERROR_MESSAGE['campaigns.slug_taken'] ?? '',
    );
  });

  it('after launch a goal change needs a reason: nothing is sent without one', async () => {
    show(makeWorld({ campaign: campaignOf('live', { goal: makeGoal() }) }));
    const user = userEvent.setup();
    const target = await screen.findByLabelText('Target');
    await user.clear(target);
    await user.type(target, '80');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      ERROR_MESSAGE['campaigns.goal_reason_required'] ?? '',
    );
    expect(goals()).toHaveLength(0);
    expect(patches()).toHaveLength(0);
  });

  it('after launch a goal change with a reason posts the new goal version', async () => {
    show(makeWorld({ campaign: campaignOf('live', { goal: makeGoal() }) }));
    const user = userEvent.setup();
    const target = await screen.findByLabelText('Target');
    await user.clear(target);
    await user.type(target, '80');
    await user.type(
      screen.getByLabelText('Reason for the goal change (required)'),
      'Partner dropped out',
    );
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(goals()).toHaveLength(1);
    });
    expect(goals()[0]?.body).toEqual({
      metric_key: 'MET-3',
      model: 'first',
      target: 80,
      direction: 'up',
      due_date: '2026-12-18',
      window_days: 90,
      secondary: [],
      guardrails: [],
      reason: 'Partner dropped out',
    });
    expect(patches()).toHaveLength(0);
  });

  it('a target-only edit keeps the attribution model, the secondary metrics and the guardrails', async () => {
    const secondary = [{ metric_key: 'MET-9', label: 'Demo requests' }];
    const guardrails = [{ metric_key: 'MET-5', max: 3 }];
    show(
      makeWorld({
        campaign: campaignOf('draft', {
          goal: makeGoal({ model: 'influenced', secondary, guardrails }),
        }),
      }),
    );
    const user = userEvent.setup();
    const target = await screen.findByLabelText('Target');
    await user.clear(target);
    await user.type(target, '75');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(goals()).toHaveLength(1);
    });
    expect(goals()[0]?.body).toMatchObject({
      target: 75,
      model: 'influenced',
      secondary,
      guardrails,
    });
  });

  it('saves an unrelated name change when the budget has minor units ($2,500.50)', async () => {
    show(
      makeWorld({
        campaign: campaignOf('draft', {
          budget_planned: { amount_minor: 250050, currency: 'USD' },
        }),
      }),
    );
    const user = userEvent.setup();
    const budget = await screen.findByLabelText('Budget');
    expect(budget).toHaveValue(2500.5);
    expect(budget).toHaveAttribute('step', '0.01');
    const name = screen.getByLabelText('Name');
    await user.clear(name);
    await user.type(name, 'Renamed campaign');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(patches()).toHaveLength(1);
    });
    expect(patches()[0]?.body).toEqual({ name: 'Renamed campaign' });
  });

  it('sends null for a cleared end date', async () => {
    show(makeWorld({ campaign: campaignOf('draft', { end: '2026-11-20' }) }));
    const user = userEvent.setup();
    await user.clear(await screen.findByLabelText('End'));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(patches()).toHaveLength(1);
    });
    expect(patches()[0]?.body).toEqual({ end: null });
  });

  it('in draft a goal change needs no reason', async () => {
    show(makeWorld({ campaign: campaignOf('draft', { goal: makeGoal() }) }));
    const user = userEvent.setup();
    const target = await screen.findByLabelText('Target');
    await user.clear(target);
    await user.type(target, '70');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(goals()).toHaveLength(1);
    });
    expect(goals()[0]?.body).not.toHaveProperty('reason');
  });

  it('retries only the goal step after the patch succeeded, never with the stale version', async () => {
    const world = makeWorld({ campaign: campaignOf('draft', { goal: makeGoal() }) });
    let goalAttempts = 0;
    serveWorld(world, (r) => {
      if (r.method === 'PATCH') {
        return { body: { ...world.campaign, name: 'Dev-tool bloggers 2', version: 2 } };
      }
      if (r.method === 'POST' && r.path === `${BASE}/goals`) {
        goalAttempts += 1;
        if (goalAttempts === 1) return problem(500, 'internal');
        return { body: world.campaign };
      }
      return undefined;
    });
    renderPage(() => (
      <EditCampaignDialog
        campaign={world.campaign}
        open
        onOpenChange={vi.fn()}
        onProposed={onProposed}
      />
    ));
    const user = userEvent.setup();
    const name = await screen.findByLabelText('Name');
    await user.clear(name);
    await user.type(name, 'Dev-tool bloggers 2');
    const target = screen.getByLabelText('Target');
    await user.clear(target);
    await user.type(target, '70');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(goals()).toHaveLength(1);
    });
    await screen.findByRole('alert');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(goals()).toHaveLength(2);
    });
    expect(patches()).toHaveLength(1);
  });

  it('is 780px wide: the dialog width is overridden, not capped', async () => {
    show(makeWorld({ campaign: campaignOf('draft') }));
    const dialog = await screen.findByRole('dialog', { name: 'Edit MC-1' });
    expect(dialog.className).toContain('@min-[600px]:w-[min(780px,calc(100%-32px))]');
    expect(dialog.className).not.toContain('max-w-[780px]');
  });

  it('a closed campaign is not editable', async () => {
    show(makeWorld({ campaign: campaignOf('closed') }));
    expect(await screen.findByLabelText('Name')).toBeDisabled();
    expect(screen.getByText('This campaign is closed and read-only.')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Save' })).toBeNull();
  });

  it('shows the read-only toast on a 403', async () => {
    const world = makeWorld({ campaign: campaignOf('draft') });
    serveWorld(world, (r) => (r.method === 'PATCH' ? problem(403, 'forbidden') : undefined));
    renderPage(() => (
      <EditCampaignDialog
        campaign={world.campaign}
        open
        onOpenChange={vi.fn()}
        onProposed={onProposed}
      />
    ));
    const user = userEvent.setup();
    const audience = await screen.findByLabelText('Audience');
    await user.type(audience, 'Developers');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith({
        title: 'You can view this campaign but not change it.',
      });
    });
  });
});

describe('Dialog accessibility', () => {
  it('has no serious axe violations in the stop, pause and reopen dialogs', async () => {
    const ui: [CampaignStatus, (c: Campaign) => ReactElement][] = [
      [
        'live',
        (c) => <StopDialog campaign={c} open onOpenChange={vi.fn()} onProposed={onProposed} />,
      ],
      [
        'live',
        (c) => <PauseDialog campaign={c} open onOpenChange={vi.fn()} onProposed={onProposed} />,
      ],
      [
        'stopped',
        (c) => <ReopenDialog campaign={c} open onOpenChange={vi.fn()} onProposed={onProposed} />,
      ],
    ];
    for (const [status, render] of ui) {
      const view = mount(
        makeWorld({ campaign: campaignOf(status), tasks: [makeTask('T-1', 'Brief')] }),
        render,
      );
      await screen.findByRole('dialog');
      expect(await runAxe(document.body)).toEqual([]);
      view.unmount();
      cleanup();
    }
  });
});
