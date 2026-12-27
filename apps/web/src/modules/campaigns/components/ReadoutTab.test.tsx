import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { guardMessage } from '../model';
import type { Measurement, ReadoutWindow, Verdict, WindowKey } from '../types';
import {
  MARCUS,
  makeMeasurement,
  makeSpend,
  makeWorld,
  problem,
  renderPage,
  serveWorld,
  type World,
} from './page-test-kit';
import { installServer, makeCampaign, requestsTo, server, viewer } from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./page-test-kit');
  return kit.pageSdkMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@wrapt/editor', async () => (await import('./page-test-kit')).editorMock());

const { ReadoutTab } = await import('./ReadoutTab');

installServer();
afterEach(() => {
  cleanup();
  delete (viewer as Record<string, unknown>).kind;
});

const BASE = '/api/v1/campaigns/MC-1';
const usd = (amount_minor: number) => ({ amount_minor, currency: 'USD' });

function win(key: WindowKey, over: Partial<ReadoutWindow> = {}): ReadoutWindow {
  return {
    base: key.startsWith('launch') ? 'launch' : 'stop',
    data_through: null,
    days: Number(key.slice(-2)),
    draft_verdict: null,
    due_date: '2026-10-20',
    key,
    numbers: null,
    readout_id: null,
    state: 'ready',
    taken_at: null,
    waiver: null,
    ...over,
  };
}
const progress = (over: Record<string, unknown> = {}) =>
  ({
    current: 52,
    target: 60,
    direction: 'up',
    due_date: '2026-11-20',
    label: 'behind',
    lookback_days: 30,
    metric_key: 'MET-3',
    metric_name: 'Signups',
    metric_version: 1,
    model: 'sourced',
    state: 'measured',
    unmeasured_reason: null,
    window_days: 30,
    ...over,
  }) as unknown as Measurement['goal'];

function open(over = {}, rest: Partial<World> = {}, write?: Parameters<typeof serveWorld>[1]) {
  const world = makeWorld({
    campaign: makeCampaign('MC-1', { name: 'Dev-tool bloggers', ...over }),
    ...rest,
  });
  serveWorld(world, write);
  const editable = (over as { status?: string }).status !== 'closed';
  renderPage(() => <ReadoutTab campaign={world.campaign} editable={editable} />);
  return world;
}
/** The panels fill from the fake server, so the button is awaited before it is clicked. */
const click = async (name: string | RegExp) => {
  await userEvent.click(await screen.findByRole('button', { name }));
};

describe('Readout windows', () => {
  const four = [
    win('launch_30'),
    win('launch_90', { state: 'scheduled', due_date: '2026-12-20' }),
    win('stop_30', {
      state: 'taken',
      taken_at: '2026-10-15T09:00:00Z',
      numbers: { goal: { metric_key: 'MET-3', current: 138, target: 120 }, spend: [usd(365000)] },
    }),
    win('stop_90', {
      state: 'waived',
      waiver: { at: '2026-10-07T12:00:00Z', by: MARCUS, reason: 'Goal met by a wide margin' },
    }),
  ];

  it('shows one panel per window with its state, dates and frozen numbers', async () => {
    open({ status: 'measuring' }, { readouts: four });
    const ready = await screen.findByRole('region', { name: 'Launch + 30 days readout' });
    expect(within(ready).getByText('Ready to write')).toBeInTheDocument();
    expect(within(ready).getByText(/Window: Sep 20 to Oct 20/)).toBeInTheDocument();
    const scheduled = screen.getByRole('region', { name: 'Launch + 90 days readout' });
    expect(within(scheduled).getByText('Scheduled')).toBeInTheDocument();
    expect(
      within(scheduled).getByText(/An agent drafts this readout on Dec 20/),
    ).toBeInTheDocument();
    const done = screen.getByRole('region', { name: 'Stop + 30 days readout' });
    expect(within(done).getByText('Done')).toBeInTheDocument();
    expect(within(done).getByText('138 of 120')).toBeInTheDocument();
    expect(within(done).getByText('$3,650')).toBeInTheDocument();
    expect(within(done).queryByRole('button')).toBeNull();
    const waived = screen.getByRole('region', { name: 'Stop + 90 days readout' });
    expect(within(waived).getByText('Waived')).toBeInTheDocument();
    expect(
      within(waived).getByText('Waived by Marcus Chen: Goal met by a wide margin'),
    ).toBeInTheDocument();
    expect(screen.queryByText('u-marcus')).toBeNull();
  });

  it('shows the frozen spend as one figure in its own currency, from either shape', async () => {
    const taken = (key: WindowKey, spend: unknown) =>
      win(key, {
        state: 'taken',
        taken_at: '2026-10-15T09:00:00Z',
        numbers: { goal: { metric_key: 'MET-3', current: 138, target: 120 }, spend },
      });
    open(
      { status: 'measuring' },
      {
        readouts: [
          taken('launch_30', { amount_minor: 120000, currency: 'EUR' }),
          taken('stop_30', null),
        ],
      },
    );
    const euro = await screen.findByRole('region', { name: 'Launch + 30 days readout' });
    expect(within(euro).getByText('€1,200')).toBeInTheDocument();
    const none = screen.getByRole('region', { name: 'Stop + 30 days readout' });
    expect(within(none).getByText('No spend entered')).toBeInTheDocument();
  });

  it('shows the secondary metrics, guardrails and metric versions frozen when taken', async () => {
    const frozen = win('launch_30', {
      state: 'taken',
      taken_at: '2026-10-15T09:00:00Z',
      numbers: {
        goal: { metric_key: 'MET-3', metric_name: 'Signups', current: 138, target: 120 },
        spend: [usd(365000)],
        secondary: [
          { metric_key: 'MET-7', name: 'Activations', version: 2, current: 3.1, baseline: 2.4 },
        ],
        guardrails: [
          {
            metric_key: 'MET-5',
            name: 'Workspaces',
            version: 1,
            current: 3.6,
            baseline: 4.4,
            tolerance_pct: 10,
            breached: true,
          },
        ],
        metric_versions: {
          goal: { metric_key: 'MET-3', version: 3 },
          secondary: [{ metric_key: 'MET-7', version: 2 }],
          guardrails: [{ metric_key: 'MET-5', version: 1 }],
        },
      },
    });
    // The live measurement has moved on: none of its figures may reach the taken panel.
    const live = makeMeasurement({
      goal: progress({ current: 150, metric_version: 9 }),
      secondary: [
        { metric_key: 'MET-7', name: 'Activations', version: 9, current: 9.9, baseline: 1 },
      ] as Measurement['secondary'],
      guardrails: [
        {
          metric_key: 'MET-5',
          name: 'Workspaces',
          version: 9,
          current: 8.8,
          baseline: 4.4,
          tolerance_pct: 10,
          breached: false,
        },
      ] as Measurement['guardrails'],
    });
    open({ status: 'measuring' }, { readouts: [frozen], measurement: live });
    const panel = await screen.findByRole('region', { name: 'Launch + 30 days readout' });
    expect(within(panel).getByText('138 of 120')).toBeInTheDocument();
    expect(
      within(panel).getByText('Activations: 3.1/day (before launch 2.4/day)'),
    ).toBeInTheDocument();
    const guardrails = within(panel).getByRole('list', { name: 'Guardrails when taken' });
    expect(guardrails).toHaveTextContent(
      'Workspaces: 3.6/day (before launch 4.4/day), tolerance 10%. Breached: worse than the tolerance',
    );
    expect(
      within(panel).getByText('Signups v3, Activations v2, Workspaces v1'),
    ).toBeInTheDocument();
    expect(within(panel).queryByText(/9\.9|8\.8|v9/)).toBeNull();
    expect(within(panel).queryByText('150 of 60')).toBeNull();
  });

  it('takes a ready window with no text, or with the text typed', async () => {
    open({ status: 'measuring' }, { readouts: [win('launch_30')] });
    await screen.findByRole('region', { name: 'Launch + 30 days readout' });
    await click('Mark readout taken');
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/readouts/launch_30:take`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/readouts/launch_30:take`)[0]?.body).toEqual({});
    await userEvent.type(screen.getByLabelText('Readout text (optional)'), 'Email won');
    await click('Mark readout taken');
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/readouts/launch_30:take`)).toHaveLength(2);
    });
    expect(requestsTo('POST', `${BASE}/readouts/launch_30:take`)[1]?.body).toEqual({
      text: { markdown: 'Email won' },
    });
  });

  it('waives only with a reason', async () => {
    open({ status: 'measuring' }, { readouts: [win('launch_30')] });
    await screen.findByRole('region', { name: 'Launch + 30 days readout' });
    await click('Waive…');
    expect(screen.getByRole('button', { name: 'Waive window' })).toBeDisabled();
    await userEvent.type(screen.getByLabelText('Reason for waiving'), 'Not needed');
    await click('Waive window');
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/readouts/launch_30:waive`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/readouts/launch_30:waive`)[0]?.body).toEqual({
      reason: 'Not needed',
    });
  });

  it('says why a window is not ready (409 window_not_ready)', async () => {
    open({ status: 'measuring' }, { readouts: [win('launch_30')] }, (request) =>
      request.method === 'POST' ? problem(409, 'campaigns.window_not_ready') : undefined,
    );
    await screen.findByRole('region', { name: 'Launch + 30 days readout' });
    await click('Mark readout taken');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'This readout window is not ready yet.',
    );
  });

  it('shows the agent refusal as text (403 agent_unsupported)', async () => {
    open({ status: 'measuring' }, { readouts: [win('launch_30')] }, (request) =>
      request.method === 'POST' ? problem(403, 'campaigns.agent_unsupported') : undefined,
    );
    await screen.findByRole('region', { name: 'Launch + 30 days readout' });
    await click('Mark readout taken');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Agents cannot do this yet. Ask a person.',
    );
  });

  it('shows an agent user no take, waive or close buttons', async () => {
    Object.assign(viewer, { kind: 'agent' });
    open(
      { status: 'measuring', allowed_actions: ['close'] },
      { readouts: [win('launch_30')], measurement: makeMeasurement({ goal: progress() }) },
    );
    await screen.findByRole('region', { name: 'Launch + 30 days readout' });
    expect(screen.queryByRole('button', { name: 'Mark readout taken' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Waive…' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Record verdict and close' })).toBeNull();
    expect(screen.getByText('Agents cannot record a verdict. Ask a person.')).toBeInTheDocument();
  });
});

describe('Verdict form', () => {
  const closable = { status: 'measuring', allowed_actions: ['close'] };
  const taken = [win('launch_30', { state: 'taken' })];
  const world = (over: Partial<World> = {}): Partial<World> => ({
    readouts: taken,
    measurement: makeMeasurement({ goal: progress() }),
    spend: [makeSpend('s-1', usd(50000))],
    ...over,
  });

  it('says the live figure is provisional and the result is computed on close', async () => {
    open(closable, world());
    const form = await screen.findByRole('region', { name: 'Final verdict' });
    expect(within(form).getByText('Now: 52 of 60 (provisional)')).toBeInTheDocument();
    expect(
      within(form).getByText('Computed from the primary window when you close.'),
    ).toBeInTheDocument();
  });

  it('shows cost per result as spend divided by results, and says why when missing', async () => {
    open(closable, world());
    const form = await screen.findByRole('region', { name: 'Final verdict' });
    await waitFor(() => {
      expect(within(form).getByText('$9.62')).toBeInTheDocument();
    });
    expect(within(form).getByText('spend divided by results')).toBeInTheDocument();
    cleanup();
    open(closable, world({ spend: [] }));
    expect(await screen.findByText('not computed: no spend entered')).toBeInTheDocument();
  });

  it('closes with the decision, learnings and cost, and leaves met out', async () => {
    open(closable, world());
    await screen.findByText('$9.62');
    await userEvent.type(screen.getByLabelText('Learnings'), 'Guest posts beat ads');
    await click('Stop');
    await click('Record verdict and close');
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}:close`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}:close`)[0]?.body).toEqual({
      verdict: {
        decision: 'stop',
        learn: 'Guest posts beat ads',
        cost_per_result: usd(962),
      },
    });
  });

  it('sets the result explicitly: met goes with the override and its reason', async () => {
    open(closable, world());
    await screen.findByText('$9.62');
    await userEvent.type(screen.getByLabelText('Learnings'), 'Learned');
    await userEvent.selectOptions(
      screen.getByLabelText('Override the computed result (optional)'),
      'Goal met',
    );
    await click('Record verdict and close');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Overriding the computed result needs a reason.',
    );
    expect(requestsTo('POST', `${BASE}:close`)).toHaveLength(0);
    await userEvent.type(screen.getByLabelText('Reason for the override'), 'Budget cut');
    await click('Record verdict and close');
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}:close`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}:close`)[0]?.body).toMatchObject({
      verdict: { met: true, override: { to: 'iterate', reason: 'Budget cut' } },
    });
  });

  it('closes an unmeasurable goal only after the result is chosen', async () => {
    const goal = progress({ current: null, state: 'unmeasured', unmeasured_reason: 'unavailable' });
    open(closable, world({ measurement: makeMeasurement({ goal }) }));
    expect(
      await screen.findByText('The goal could not be measured: choose Goal met or Goal missed.'),
    ).toBeInTheDocument();
    await userEvent.type(screen.getByLabelText('Learnings'), 'Learned');
    await click('Record verdict and close');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'The goal could not be measured. Choose Goal met or Goal missed.',
    );
    expect(requestsTo('POST', `${BASE}:close`)).toHaveLength(0);
    await userEvent.selectOptions(
      screen.getByLabelText('Set the result (required)'),
      'Goal missed',
    );
    await userEvent.type(screen.getByLabelText('Reason for the override'), 'Counted by hand');
    await click('Record verdict and close');
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}:close`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}:close`)[0]?.body).toMatchObject({
      verdict: { met: false, override: { reason: 'Counted by hand' } },
    });
  });

  it('keeps close disabled while the spend is still loading', async () => {
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get(`${BASE}/spend`, async () => {
        await gate;
        return HttpResponse.json({
          items: [],
          total: usd(50000),
          budget_planned: null,
          burn: null,
        });
      }),
    );
    try {
      open(closable, world());
      expect(await screen.findByText('Loading the measurement and spend…')).toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Record verdict and close' })).toBeDisabled();
      release();
      await screen.findByText('$9.62');
      expect(screen.getByRole('button', { name: 'Record verdict and close' })).toBeEnabled();
    } finally {
      release();
      server.resetHandlers();
    }
  });

  it('shows a failed read with Retry and does not close until it succeeds', async () => {
    let failing = true;
    open(closable, world(), (request) =>
      failing && request.method === 'GET' && request.path === `${BASE}/spend`
        ? { status: 500, body: { code: 'internal' } }
        : undefined,
    );
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Could not load the measurement or spend',
    );
    const closeButton = screen.getByRole('button', { name: 'Record verdict and close' });
    expect(closeButton).toBeDisabled();
    await userEvent.type(screen.getByLabelText('Learnings'), 'Learned');
    await userEvent.click(closeButton);
    expect(requestsTo('POST', `${BASE}:close`)).toHaveLength(0);
    failing = false;
    await click('Retry');
    await screen.findByText('$9.62');
    expect(screen.getByRole('button', { name: 'Record verdict and close' })).toBeEnabled();
  });

  it('needs a waive reason while a window is pending, and sends it', async () => {
    open(closable, world({ readouts: [win('launch_30', { state: 'taken' }), win('launch_90')] }));
    await screen.findByText('1 readout window still pending');
    await screen.findByText('Now: 52 of 60 (provisional)');
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Record verdict and close' })).toBeEnabled();
    });
    await userEvent.type(screen.getByLabelText('Learnings'), 'Learned');
    await click('Record verdict and close');
    expect(await screen.findByRole('alert')).toHaveTextContent(/still pending/);
    expect(requestsTo('POST', `${BASE}:close`)).toHaveLength(0);
    await userEvent.type(screen.getByPlaceholderText('Waive with reason'), 'Not needed');
    await click('Record verdict and close');
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}:close`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}:close`)[0]?.body).toMatchObject({
      verdict: { waive: { reason: 'Not needed' } },
    });
  });

  it('shows a refused guard as text', async () => {
    open(closable, world(), (request) =>
      request.method === 'POST'
        ? problem(409, 'campaigns.guard_failed', { guard: 'readouts' })
        : undefined,
    );
    await screen.findByText('$9.62');
    await userEvent.type(screen.getByLabelText('Learnings'), 'Learned');
    await click('Record verdict and close');
    expect(await screen.findByRole('alert')).toHaveTextContent(guardMessage('readouts'));
  });

  it('is not offered before the campaign can be closed', async () => {
    open({ status: 'live' }, world());
    expect(
      await screen.findByText(/Available when the campaign ends or is stopped/),
    ).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Record verdict and close' })).toBeNull();
  });
});

describe('Recorded verdict', () => {
  const verdict = (over: Partial<Verdict> = {}): Verdict =>
    ({
      at: '2026-10-30T10:00:00Z',
      by: MARCUS,
      computed: {
        data_through: null,
        direction: 'up',
        met: false,
        metric_version: 1,
        model: 'sourced',
        target: 60,
        value: 52,
      },
      corrections: [],
      cost_per_result: usd(962),
      decision: 'iterate',
      learn: 'Guest posts beat ads',
      met: true,
      override: { to: 'scale', reason: 'Late conversions' },
      waiver: { reason: 'Not needed', windows: ['stop_90'] },
      ...over,
    }) as Verdict;
  const closed = (v: Verdict, extra = {}) => ({
    status: 'closed',
    verdict: v,
    allowed_actions: [],
    ...extra,
  });

  it('shows the result, override, waiver, corrections and learnings by name', async () => {
    open(
      closed(
        verdict({
          corrections: [
            { at: '2026-11-01T10:00:00Z', by: MARCUS, reason: 'Typo', was: 'Guest post beat ads' },
          ],
        }),
      ),
      { readouts: [win('launch_30', { state: 'taken' })] },
    );
    const box = await screen.findByRole('region', { name: 'Recorded verdict' });
    expect(within(box).getByText('Goal met')).toBeInTheDocument();
    expect(within(box).getByText('Iterate')).toBeInTheDocument();
    expect(within(box).getByText('Marcus Chen · Oct 30')).toBeInTheDocument();
    expect(within(box).getByText('$9.62')).toBeInTheDocument();
    expect(
      within(box).getByText(
        'Goal missed: 52 against a target of 60. Overridden to Goal met: Late conversions',
      ),
    ).toBeInTheDocument();
    expect(within(box).getByText('Stop + 90: Not needed')).toBeInTheDocument();
    expect(
      within(box).getByText(/Typo \(Marcus Chen\)\. Was: Guest post beat ads/),
    ).toBeInTheDocument();
    expect(within(box).getByText('Guest posts beat ads')).toBeInTheDocument();
  });

  it('lets the owner or an admin correct the learning with a reason', async () => {
    open(closed(verdict(), { allowed_actions: ['correct_verdict'] }));
    await click('Correct the verdict');
    expect(screen.getByRole('button', { name: 'Save correction' })).toBeDisabled();
    await userEvent.type(screen.getByLabelText('Reason for the correction'), 'Wrong source');
    await click('Save correction');
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}:correctVerdict`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}:correctVerdict`)[0]?.body).toEqual({
      learn: 'Guest posts beat ads',
      reason: 'Wrong source',
    });
  });

  it('offers no correction to an ordinary reader', async () => {
    viewer.role = 'member';
    open(closed(verdict()));
    await screen.findByRole('region', { name: 'Recorded verdict' });
    expect(screen.queryByRole('button', { name: 'Correct the verdict' })).toBeNull();
  });

  it('offers a follow-up draft after scale or iterate, and not after stop', async () => {
    open(closed(verdict({ decision: 'scale' })));
    expect(
      await screen.findByRole('button', { name: 'Create a follow-up campaign draft' }),
    ).toBeInTheDocument();
    cleanup();
    open(closed(verdict({ decision: 'stop' })));
    await screen.findByRole('region', { name: 'Recorded verdict' });
    expect(screen.queryByRole('button', { name: 'Create a follow-up campaign draft' })).toBeNull();
  });

  it('opens the New campaign dialog prefilled from the closed campaign', async () => {
    open(closed(verdict({ decision: 'iterate' }), { audience: 'Dev-tool readers' }));
    await click('Create a follow-up campaign draft');
    expect(await screen.findByLabelText('Name')).toHaveValue('Follow-up: Dev-tool bloggers');
    expect(screen.getByLabelText('Audience')).toHaveValue('Dev-tool readers');
  });
});

describe('Pre/post impact', () => {
  it('labels the estimate observational with its status, flags and the caveat', async () => {
    open(
      { status: 'live' },
      {
        measurement: makeMeasurement({
          impact: {
            annotation_id: 'a-1',
            ci_high: 12,
            ci_low: 2,
            estimate: 7.5,
            flags: ['confounded'],
            method: 'pre/post (observational)',
            metric_version: 1,
            status: 'ok',
          },
        }),
      },
    );
    const panel = await screen.findByRole('region', { name: 'Pre/post impact readout' });
    expect(await within(panel).findByText('+7.5')).toBeInTheDocument();
    expect(within(panel).getByText('pre/post (observational)')).toBeInTheDocument();
    expect(within(panel).getByText('Ok')).toBeInTheDocument();
    expect(within(panel).getByText('Confounded')).toBeInTheDocument();
    expect(within(panel).getByText(/read it as a signal, not proof/)).toBeInTheDocument();
  });

  it('says why there is no impact, with no number', async () => {
    open({ status: 'live', launched_at: null }, {});
    const panel = await screen.findByRole('region', { name: 'Pre/post impact readout' });
    expect(within(panel).getByText(/the campaign is not launched/)).toBeInTheDocument();
    expect(within(panel).queryByText('Change')).toBeNull();
  });
});

describe('Holdout or A/B test', () => {
  const linked = {
    ab: { key: 'AB-13', title: 'Report generation', status: 'running', url: '/ab/AB-13' },
    holdout: null,
    lift: {
      metric: 'Activation',
      relative_lift: 0.09,
      ci_low: -0.02,
      ci_high: 0.2,
      level: 0.95,
      label: 'causal',
    },
  };
  const serveExperiment = (r: { method: string; path: string }) =>
    r.method === 'GET' && r.path === `${BASE}/experiment` ? { body: linked } : undefined;

  it('follows the observational pre/post panel and labels the lift causal', async () => {
    open({ status: 'measuring' }, {}, serveExperiment);
    const prepost = await screen.findByRole('region', { name: 'Pre/post impact readout' });
    const panel = await screen.findByRole('region', { name: 'Holdout or A/B test' });
    expect(within(prepost).getByText('pre/post (observational)')).toBeInTheDocument();
    expect(prepost.compareDocumentPosition(panel) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(await within(panel).findByText('Causal')).toBeInTheDocument();
    expect(within(panel).getByText('+9.0%')).toBeInTheDocument();
    expect(within(panel).getByRole('button', { name: 'Unlink A/B test' })).toBeInTheDocument();
  });

  it('is read-only on a closed campaign', async () => {
    open({ status: 'closed' }, {}, serveExperiment);
    const panel = await screen.findByRole('region', { name: 'Holdout or A/B test' });
    expect(await within(panel).findByText('Causal')).toBeInTheDocument();
    expect(within(panel).queryByRole('button')).toBeNull();
  });
});
