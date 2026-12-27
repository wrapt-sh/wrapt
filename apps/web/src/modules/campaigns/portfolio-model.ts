import { moneyOrDash } from './currency-model';
import { formatMoney, typeLabel } from './model';
import type { PortfolioFigures, PortfolioGroup } from './types';

/*
 * The portfolio's text (mockup `cpPortfolioTab`): six tiles, the table cells and the leads bars,
 * all from the server's figures. A missing amount or attainment is a dash and never a zero; a
 * count of leads is a number (a row with none shows a dash, as the mockup does). Nothing is
 * summed or converted here: the totals, the types and the rows all come from the server.
 */

export const DASH = '–';

const count = (n: number): string => n.toLocaleString('en-US');

/** "82%"; above 100 it stays as the number says. */
export const attainmentText = (ratio: number | null): string =>
  ratio === null ? DASH : `${String(Math.round(ratio * 100))}%`;

/** The meter's fill, 0 to 100, or `null` when there is no attainment. */
export const attainmentPercent = (ratio: number | null): number | null =>
  ratio === null ? null : Math.min(100, Math.max(0, Math.round(ratio * 100)));

export interface Tile {
  label: string;
  value: string;
  note: string;
}

/** The note under "Spend vs budget": the planned budget, and the share spent when both exist. */
function budgetNote(f: PortfolioFigures): string {
  if (f.budget_planned === null) return 'No planned budget';
  const planned = `of ${formatMoney(f.budget_planned)} planned`;
  const { spend, budget_planned: budget } = f;
  if (spend === null || spend.currency !== budget.currency || budget.amount_minor <= 0) {
    return planned;
  }
  return `${planned} (${String(Math.round((spend.amount_minor / budget.amount_minor) * 100))}%)`;
}

export function tilesOf(totals: PortfolioFigures): Tile[] {
  return [
    {
      label: 'Live campaigns',
      value: count(totals.live),
      note: `${count(totals.campaigns)} in this view`,
    },
    { label: 'Spend vs budget', value: moneyOrDash(totals.spend), note: budgetNote(totals) },
    { label: 'Leads', value: count(totals.leads), note: 'Each person counted once' },
    {
      label: 'Cost per lead',
      value: moneyOrDash(totals.cost_per_lead),
      note: 'Spend divided by leads',
    },
    { label: 'Pipeline', value: moneyOrDash(totals.pipeline), note: `${count(totals.won)} won` },
    {
      label: 'Goal attainment',
      value: attainmentText(totals.goal_attainment),
      note: 'Average of current over target',
    },
  ];
}

export interface RowFigures {
  spend: string;
  leads: string;
  costPerLead: string;
  pipeline: string;
  attainment: string;
  attainmentPercent: number | null;
}

/** The cells of a campaign row, and the same figures of a type row. */
export function rowFigures(f: PortfolioFigures): RowFigures {
  return {
    spend: moneyOrDash(f.spend),
    leads: f.leads === 0 ? DASH : count(f.leads),
    costPerLead: moneyOrDash(f.cost_per_lead),
    pipeline: moneyOrDash(f.pipeline),
    attainment: attainmentText(f.goal_attainment),
    attainmentPercent: attainmentPercent(f.goal_attainment),
  };
}

const DECISION: Readonly<Record<string, string>> = {
  scale: 'Scale',
  iterate: 'Iterate',
  stop: 'Stop',
};

/** The recorded decision of a row ("Scale"), or `null` when none is recorded. */
export function verdictLabel(verdict: string | null): string | null {
  return verdict === null ? null : (DECISION[verdict] ?? verdict);
}

export interface LeadBar {
  type: PortfolioGroup['type'];
  label: string;
  text: string;
  /** Percent of the largest type's leads. */
  width: number;
}

/** "Leads by type": a bar per type, scaled to the largest. */
export function leadBars(groups: readonly PortfolioGroup[]): LeadBar[] {
  const max = Math.max(1, ...groups.map((g) => g.figures.leads));
  return groups.map((g) => ({
    type: g.type,
    label: typeLabel(g.type),
    text: count(g.figures.leads),
    width: (g.figures.leads / max) * 100,
  }));
}

export const campaignCountText = (n: number): string => `${count(n)} campaign${n === 1 ? '' : 's'}`;
