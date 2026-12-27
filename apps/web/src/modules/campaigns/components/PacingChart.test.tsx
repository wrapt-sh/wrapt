import { cleanup, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { pacingChartModel } from '../measure-model';
import type { GoalProgress, Pacing } from '../types';
import { makeGoal, makeMeasurement, makeWorld, renderPage, serveWorld } from './page-test-kit';
import { installServer, makeCampaign } from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./page-test-kit');
  return kit.pageSdkMock(await importOriginal<Record<string, unknown>>());
});

const { PacingChart, pacingSeries } = await import('./PacingChart');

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
const LAUNCHED = '2026-10-12T09:00:00Z';
const model = (p: Pacing, launchedAt: string | null = LAUNCHED) =>
  pacingChartModel({
    launchedAt,
    asOf: '2026-10-20T12:00:00Z',
    goal: progress(),
    pacing: p,
  });
const modelOrThrow = (p: Pacing) => {
  const m = model(p);
  if (m === null) throw new Error('the launched campaign has a chart model');
  return m;
};
const ids = (p: Pacing) => {
  const m = model(p);
  return m === null ? [] : pacingSeries(m).map((s) => s.id);
};

describe('pacingSeries (authoritative points only)', () => {
  it('a delayed launch draws the axis from the launch day, not the planned start', () => {
    const m = modelOrThrow(pacing());
    expect(m.from).toBe('2026-10-12');
    const line = pacingSeries(m).find((s) => s.id === 'expected');
    expect(line?.label).toBe('Pacing line');
    expect(line?.data).toEqual([
      { x: '2026-10-12', y: 0 },
      { x: '2026-10-20', y: 20 },
      { x: '2026-12-18', y: 60 },
    ]);
  });

  it('draws current, projection and target at the dates the API states, nothing between', () => {
    const series = pacingSeries(modelOrThrow(pacing()));
    expect(series.find((s) => s.id === 'current')?.data).toEqual([{ x: '2026-10-20', y: 24 }]);
    expect(series.find((s) => s.id === 'projection')?.data).toEqual([
      { x: '2026-10-20', y: 24 },
      { x: '2026-12-18', y: 72 },
    ]);
    expect(series.find((s) => s.id === 'target')?.data).toEqual([{ x: '2026-12-18', y: 60 }]);
  });

  it('paused days: no expected line, only today', () => {
    const series = pacingSeries(modelOrThrow(pacing({ paused_days: 5 })));
    const expected = series.find((s) => s.id === 'expected');
    expect(expected?.label).toBe('Expected today');
    expect(expected?.data).toEqual([{ x: '2026-10-20', y: 20 }]);
  });

  it('a weekly curve: no expected line', () => {
    const expected = pacingSeries(modelOrThrow(pacing({ curve: 'weekly' }))).find(
      (s) => s.id === 'expected',
    );
    expect(expected?.data).toHaveLength(1);
  });

  it('no forecast: no projection series', () => {
    expect(ids(pacing({ forecast: null }))).not.toContain('projection');
  });

  it('not launched: no model at all', () => {
    expect(model(pacing(), null)).toBeNull();
  });
});

function show(world: Parameters<typeof makeWorld>[0]) {
  const w = makeWorld(world);
  serveWorld(w);
  return renderPage(() => <PacingChart campaign={w.campaign} />);
}

describe('PacingChart', () => {
  it('a launched, measured campaign draws a chart whose table lists only the stated points', async () => {
    const goal = makeGoal();
    show({
      campaign: makeCampaign('MC-1', { goal, launched_at: LAUNCHED }),
      measurement: makeMeasurement({ goal: progress(), pacing: pacing() }),
    });
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Table' }));
    // The kit names the scrollable region around the table, not the table itself.
    const region = await screen.findByRole('region', { name: 'Cumulative result vs pacing table' });
    const table = within(within(region).getByRole('table'));
    // Launch day, today and the due date: three rows, no daily series.
    expect(table.getAllByRole('row')).toHaveLength(1 + 3);
    expect(table.getByText('Projection')).toBeInTheDocument();
    expect(table.getByText('Current')).toBeInTheDocument();
  });

  it('a campaign that has not launched says there is no data yet', async () => {
    show({
      campaign: makeCampaign('MC-1', { goal: makeGoal(), launched_at: null }),
      measurement: makeMeasurement({
        goal: progress({ current: null, state: 'unmeasured', unmeasured_reason: 'not_launched' }),
      }),
    });
    expect(
      await screen.findByText('Not measured yet: the campaign has not launched.'),
    ).toBeInTheDocument();
    expect(screen.queryByRole('figure')).toBeNull();
  });

  it('without a goal says the chart starts when the campaign launches', async () => {
    show({ campaign: makeCampaign('MC-1') });
    expect(
      await screen.findByText('No data yet. The chart starts when the campaign launches.'),
    ).toBeInTheDocument();
  });
});
