import { cleanup, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  makeGoal,
  makeMeasurement,
  makeWorld,
  renderPage,
  serveWorld,
  type World,
} from './page-test-kit';
import { installServer, makeCampaign } from './test-kit';
import type { GoalProgress, Pacing, ReadoutWindow } from '../types';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./page-test-kit');
  return kit.pageSdkMock(await importOriginal<Record<string, unknown>>());
});

const { GoalPanel } = await import('./GoalPanel');

installServer();
afterEach(cleanup);

const progress = (over: Partial<GoalProgress> = {}): GoalProgress => ({
  current: 24,
  direction: 'up',
  due_date: '2026-12-18',
  label: null,
  lookback_days: 30,
  metric_key: 'MET-3',
  metric_name: 'Signups',
  metric_version: 1,
  model: 'first',
  state: 'measured',
  target: 60,
  unmeasured_reason: null,
  window_days: 90,
  ...over,
});
const pacing = (over: Partial<Pacing> = {}): Pacing => ({
  current: 24,
  curve: 'linear',
  expected_today: 20,
  forecast: 72,
  forecast_label: 'projection',
  label: 'ahead',
  paused_days: 0,
  ratio: 1.2,
  thresholds: { ahead_pct: 110, behind_pct: 90 },
  ...over,
});
const windowOf = (over: Partial<ReadoutWindow> = {}): ReadoutWindow => ({
  base: 'launch',
  data_through: null,
  days: 30,
  draft_verdict: null,
  due_date: '2026-11-05',
  key: 'launch_30',
  numbers: null,
  readout_id: null,
  state: 'scheduled',
  taken_at: null,
  waiver: null,
  ...over,
});

function show(world: Partial<World>, status: 'live' | 'closed' = 'live') {
  const goal = makeGoal();
  const full = makeWorld({
    campaign: makeCampaign('MC-1', { goal, status }),
    goals: [goal],
    ...world,
  });
  serveWorld(full);
  return renderPage(() => <GoalPanel campaign={full.campaign} />);
}
const panel = () => screen.findByRole('region', { name: 'Goal' });

describe('GoalPanel progress', () => {
  it('no longer says progress arrives with CM3b', async () => {
    show({ measurement: makeMeasurement({ goal: progress(), pacing: pacing() }) });
    await screen.findByText('of 60');
    expect(screen.queryByText(/arrive with measurement/)).toBeNull();
  });

  it('measured: current of target, the label, expected today, and the forecast as a projection', async () => {
    show({ measurement: makeMeasurement({ goal: progress(), pacing: pacing() }) });
    const p = within(await panel());
    expect(await p.findByText('24')).toBeInTheDocument();
    expect(p.getByText('of 60')).toBeInTheDocument();
    expect(p.getByText('Ahead')).toBeInTheDocument();
    expect(p.getByText(/Expected by today 20/)).toBeInTheDocument();
    expect(p.getByText(/Projection: 72 by Dec 18/)).toBeInTheDocument();
    expect(p.getByRole('meter', { name: 'Goal progress' })).toHaveAttribute('aria-valuenow', '40');
    expect(p.getByTestId('expected-tick')).toHaveAttribute('title', 'Expected by today 20');
  });

  it('shows no forecast when the API sent none', async () => {
    show({
      measurement: makeMeasurement({ goal: progress(), pacing: pacing({ forecast: null }) }),
    });
    const p = within(await panel());
    await p.findByText('of 60');
    expect(p.getByText(/Expected by today 20/)).toBeInTheDocument();
    expect(p.queryByText(/Projection/)).toBeNull();
  });

  it('a closed campaign shows the result without expected today or the forecast', async () => {
    show({ measurement: makeMeasurement({ goal: progress(), pacing: pacing() }) }, 'closed');
    const p = within(await panel());
    await p.findByText('of 60');
    expect(p.queryByText(/Expected by today/)).toBeNull();
    expect(p.queryByText(/Projection/)).toBeNull();
  });

  it('unmeasured: says why, shows the target and no figure or meter', async () => {
    show({
      measurement: makeMeasurement({
        goal: progress({ current: null, state: 'unmeasured', unmeasured_reason: 'not_launched' }),
      }),
    });
    const p = within(await panel());
    expect(
      await p.findByText('Not measured yet: the campaign has not launched.'),
    ).toBeInTheDocument();
    expect(p.getByText('60')).toBeInTheDocument();
    expect(p.queryByRole('meter')).toBeNull();
    expect(p.queryByText(/%/)).toBeNull();
    expect(p.queryByText(/of 60/)).toBeNull();
  });

  it('unavailable analytics is said, not shown as zero', async () => {
    show({
      measurement: makeMeasurement({
        goal: progress({ current: null, state: 'unmeasured', unmeasured_reason: 'unavailable' }),
      }),
    });
    expect(
      await within(await panel()).findByText(
        'Not measured: the analytics read is unavailable right now.',
      ),
    ).toBeInTheDocument();
  });

  it('an observational goal carries the "not attributed" label', async () => {
    show({
      measurement: makeMeasurement({
        goal: progress({ label: 'not attributed', model: 'observational' }),
        pacing: pacing(),
      }),
    });
    expect(await within(await panel()).findByText('not attributed')).toBeInTheDocument();
  });

  it('shows the readout windows as chips with their state', async () => {
    show({
      measurement: makeMeasurement({ goal: progress(), pacing: pacing() }),
      readouts: [
        windowOf(),
        windowOf({ days: 90, key: 'launch_90', due_date: '2026-12-05', state: 'taken' }),
      ],
    });
    const p = within(await panel());
    expect(await p.findByText('Launch + 30 · Nov 5 · Scheduled')).toBeInTheDocument();
    expect(p.getByText('Launch + 90 · Dec 5 · Done')).toBeInTheDocument();
    expect(p.getByText('Primary window 90 days')).toBeInTheDocument();
  });

  it('lists secondary metrics and flags a breached guardrail', async () => {
    show({
      measurement: makeMeasurement({
        goal: progress(),
        pacing: pacing(),
        secondary: [
          { baseline: 3, current: 4.2, metric_key: 'MET-5', name: 'Demo requests', version: 1 },
        ],
        guardrails: [
          {
            baseline: 10,
            breached: true,
            current: 7,
            metric_key: 'MET-9',
            name: 'Trial starts',
            tolerance_pct: 15,
            version: 1,
          },
          {
            baseline: 2,
            breached: false,
            current: 2,
            metric_key: 'MET-10',
            name: 'Unsubscribes',
            tolerance_pct: 20,
            version: 1,
          },
        ],
      }),
    });
    const p = within(await panel());
    const secondary = within(await p.findByRole('list', { name: 'Secondary metrics' }));
    expect(secondary.getByText('Demo requests: 4.2/day (before launch 3/day)')).toBeInTheDocument();
    const [breached, fine] = within(p.getByRole('list', { name: 'Guardrails' })).getAllByRole(
      'listitem',
    );
    expect(breached).toHaveTextContent(
      'Guardrail: Trial starts: 7/day (before launch 10/day), tolerance 15%. Breached: worse than the tolerance',
    );
    expect(breached).toHaveClass('text-bad-ink');
    expect(fine).not.toHaveTextContent('Breached');
  });

  it('keeps the goal as set: who set it and when', async () => {
    show({ measurement: makeMeasurement({ goal: progress(), pacing: pacing() }) });
    const p = within(await panel());
    expect(await p.findByText('Set by Sofia Reyes')).toBeInTheDocument();
    expect(p.getByText('Higher is better')).toBeInTheDocument();
  });
});
