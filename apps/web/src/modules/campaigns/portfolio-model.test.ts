import { describe, expect, it } from 'vitest';
import {
  attainmentPercent,
  attainmentText,
  campaignCountText,
  leadBars,
  rowFigures,
  tilesOf,
  verdictLabel,
} from './portfolio-model';
import type { PortfolioFigures } from './types';

const usd = (cents: number) => ({ amount_minor: cents, currency: 'USD' });

const figures = (over: Partial<PortfolioFigures> = {}): PortfolioFigures => ({
  campaigns: 4,
  live: 2,
  spend: usd(120000),
  budget_planned: usd(400000),
  leads: 1200,
  cost_per_lead: usd(100),
  pipeline: usd(5000000),
  won: 3,
  goal_attainment: 0.82,
  ...over,
});

describe('tiles', () => {
  it('shows the six tiles of the mockup in order', () => {
    expect(tilesOf(figures())).toEqual([
      { label: 'Live campaigns', value: '2', note: '4 in this view' },
      { label: 'Spend vs budget', value: '$1,200', note: 'of $4,000 planned (30%)' },
      { label: 'Leads', value: '1,200', note: 'Each person counted once' },
      { label: 'Cost per lead', value: '$1', note: 'Spend divided by leads' },
      { label: 'Pipeline', value: '$50,000', note: '3 won' },
      { label: 'Goal attainment', value: '82%', note: 'Average of current over target' },
    ]);
  });

  it('shows a dash, never zero, for money and attainment that are not known', () => {
    const tiles = tilesOf(
      figures({
        spend: null,
        budget_planned: null,
        cost_per_lead: null,
        pipeline: null,
        goal_attainment: null,
        leads: 0,
        campaigns: 0,
        live: 0,
        won: 0,
      }),
    );
    expect(tiles.map((t) => t.value)).toEqual(['0', '–', '0', '–', '–', '–']);
    expect(tiles[1]?.note).toBe('No planned budget');
  });

  it('notes the budget alone when there is no spend yet, and no percent for a zero budget', () => {
    expect(tilesOf(figures({ spend: null }))[1]).toEqual({
      label: 'Spend vs budget',
      value: '–',
      note: 'of $4,000 planned',
    });
    expect(tilesOf(figures({ budget_planned: usd(0) }))[1]?.note).toBe('of $0 planned');
  });

  it('shows the amounts in their own currency', () => {
    const tiles = tilesOf(
      figures({ spend: { amount_minor: 50000, currency: 'EUR' }, budget_planned: null }),
    );
    expect(tiles[1]?.value).toBe('€500');
  });
});

describe('rows', () => {
  it('formats a row with dashes for what is missing', () => {
    expect(rowFigures(figures())).toEqual({
      spend: '$1,200',
      leads: '1,200',
      costPerLead: '$1',
      pipeline: '$50,000',
      attainment: '82%',
      attainmentPercent: 82,
    });
    expect(
      rowFigures(
        figures({
          spend: null,
          leads: 0,
          cost_per_lead: null,
          pipeline: null,
          goal_attainment: null,
        }),
      ),
    ).toEqual({
      spend: '–',
      leads: '–',
      costPerLead: '–',
      pipeline: '–',
      attainment: '–',
      attainmentPercent: null,
    });
  });

  it('keeps attainment above 100 percent as text, and caps the bar', () => {
    expect(attainmentText(1.5)).toBe('150%');
    expect(attainmentPercent(1.5)).toBe(100);
    expect(attainmentText(0)).toBe('0%');
    expect(attainmentPercent(0)).toBe(0);
    expect(attainmentText(null)).toBe('–');
  });

  it('names the verdict decision, and a dash when there is none', () => {
    expect(verdictLabel('scale')).toBe('Scale');
    expect(verdictLabel('iterate')).toBe('Iterate');
    expect(verdictLabel('stop')).toBe('Stop');
    expect(verdictLabel(null)).toBeNull();
    expect(verdictLabel('something-new')).toBe('something-new');
  });
});

describe('by type', () => {
  it('scales the leads bars to the largest type', () => {
    const bars = leadBars([
      { type: 'webinar', figures: figures({ leads: 800 }) },
      { type: 'paid_ads', figures: figures({ leads: 200 }) },
      { type: 'event', figures: figures({ leads: 0 }) },
    ]);
    expect(bars.map((b) => [b.label, b.text, b.width])).toEqual([
      ['Webinar', '800', 100],
      ['Paid ads', '200', 25],
      ['Event', '0', 0],
    ]);
  });

  it('has no bars without types, and no division by zero when all are empty', () => {
    expect(leadBars([])).toEqual([]);
    expect(leadBars([{ type: 'pr', figures: figures({ leads: 0 }) }])[0]?.width).toBe(0);
  });
});

describe('count text', () => {
  it('says campaign or campaigns', () => {
    expect(campaignCountText(0)).toBe('0 campaigns');
    expect(campaignCountText(1)).toBe('1 campaign');
    expect(campaignCountText(12)).toBe('12 campaigns');
  });
});
