import { cleanup, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { makeFunnel, makeMeasurement, makeWorld, renderPage, serveWorld } from './page-test-kit';
import { installServer } from './test-kit';
import type { Funnel, FunnelStage } from '../types';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./page-test-kit');
  return kit.pageSdkMock(await importOriginal<Record<string, unknown>>());
});

const { FunnelPanel } = await import('./FunnelPanel');
const { CoverageNote } = await import('./CoverageNote');

installServer();
afterEach(cleanup);

const usd = (amount_minor: number) => ({ amount_minor, currency: 'USD' });
const stage = (key: FunnelStage['key'], over: Partial<FunnelStage> = {}): FunnelStage => ({
  amount: null,
  available: true,
  cost_per: null,
  cost_reason: null,
  count: null,
  key,
  unavailable_reason: null,
  ...over,
});
const funnel = (stages: FunnelStage[], over: Partial<Funnel> = {}): Funnel =>
  makeFunnel({ stages, ...over });

const STAGES: FunnelStage[] = [
  stage('spend', { amount: [usd(42000)] }),
  stage('reach', { count: 10000 }),
  stage('engagement', { count: 1000, cost_per: usd(4200) }),
  stage('leads', { count: 100, cost_per: usd(42000) }),
  stage('qualified', { count: 25, cost_per: usd(168000) }),
  stage('pipeline', { amount: [usd(5000000)] }),
  stage('won', { count: 5, amount: [usd(1200000)], cost_per: usd(840000) }),
];

function show(f: Funnel) {
  serveWorld(makeWorld({ funnel: f }));
  return renderPage(() => <FunnelPanel campaignKey="MC-1" />);
}
const rowOf = async (label: string) => {
  const table = within(await screen.findByRole('table', { name: 'Funnel by stage' }));
  return within(table.getByRole('rowheader', { name: label }).closest('[role=row]') as HTMLElement);
};

describe('FunnelPanel', () => {
  it('lists the stages with count, conversion from the stage before and cost each', async () => {
    show(funnel(STAGES, { pipeline_per_spend: { currency: 'USD', ratio: 119, reason: null } }));
    const leads = await rowOf('Leads');
    expect(leads.getByText('100')).toBeInTheDocument();
    expect(leads.getByText('10%')).toBeInTheDocument();
    expect(leads.getByText('$420')).toBeInTheDocument();
    const won = await rowOf('Won');
    expect(won.getByText('5 · $12,000')).toBeInTheDocument();
    expect(won.getByText('20%')).toBeInTheDocument();
    expect((await rowOf('Spend')).getByText('$420')).toBeInTheDocument();
    expect((await rowOf('Pipeline')).getByText('$50,000')).toBeInTheDocument();
  });

  it('shows pipeline per spend', async () => {
    show(funnel(STAGES, { pipeline_per_spend: { currency: 'USD', ratio: 3.2, reason: null } }));
    expect(await screen.findByText('Pipeline per spend: 3.2x')).toBeInTheDocument();
  });

  it('says "no spend entered", never a zero, and no cost when spend is missing', async () => {
    show(
      funnel(
        [
          stage('spend', { amount: [] }),
          stage('reach', { count: 500 }),
          stage('engagement', { count: 50, cost_reason: 'no_spend' }),
        ],
        { pipeline_per_spend: { currency: null, ratio: null, reason: 'no_spend' } },
      ),
    );
    expect((await rowOf('Spend')).getByText('no spend entered')).toBeInTheDocument();
    expect((await rowOf('Engagement')).getByText('no spend entered')).toBeInTheDocument();
    expect(screen.getByText('Pipeline per spend: no spend entered')).toBeInTheDocument();
    expect(screen.queryByText('$0')).toBeNull();
  });

  it('shows one figure in the currency it has, never a sum or a second currency', async () => {
    show(funnel([stage('spend', { amount: [{ amount_minor: 9000, currency: 'EUR' }] })]));
    const spend = await rowOf('Spend');
    expect(spend.getByText('€90')).toBeInTheDocument();
    expect(screen.queryByText(/\$/)).toBeNull();
  });

  it('hidden revenue shows counts only', async () => {
    show(
      funnel([
        stage('qualified', { count: 25 }),
        stage('pipeline', { available: false, unavailable_reason: 'no_revenue_access' }),
        stage('won', { count: 5, amount: null }),
      ]),
    );
    expect((await rowOf('Won')).getByText('5')).toBeInTheDocument();
    expect(screen.queryByText(/\$/)).toBeNull();
    expect((await rowOf('Pipeline')).getByText('No revenue access')).toBeInTheDocument();
  });
});

describe('CoverageNote', () => {
  const note = (over: Parameters<typeof makeMeasurement>[0]) => {
    serveWorld(makeWorld({ measurement: makeMeasurement(over) }));
    return renderPage(() => <CoverageNote campaignKey="MC-1" />);
  };

  it('says "coverage unknown" as the API sends it', async () => {
    note({
      coverage: {
        events: { all_conversions: 0, by_consented: 0 },
        label: 'coverage unknown',
        persons: { attributed_elsewhere: 0, attributed_here: 0, converted_no_tracked_touch: 0 },
        reconcilable: false,
      },
    });
    expect(await screen.findByText(/Coverage: coverage unknown\./)).toBeInTheDocument();
  });

  it('counts consent: events without consent are "unknown – no consent"', async () => {
    note({
      corrections: 2,
      coverage: {
        events: { all_conversions: 10, by_consented: 7 },
        label: null,
        persons: { attributed_elsewhere: 1, attributed_here: 4, converted_no_tracked_touch: 1 },
        reconcilable: true,
      },
    });
    const text = (await screen.findByText(/conversion events/)).textContent;
    expect(text).toContain('7 of 10 conversion events come from consented visitors.');
    expect(text).toContain('3 events: unknown – no consent.');
    expect(text).toContain('1 converting person has no tracked touch.');
    expect(text).toContain('2 corrections applied.');
  });
});
