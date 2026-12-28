import type { ImportProgress, RevenueSourceSummary, RevenueStatus } from './types';

/** How one line of a running import reads. */
export interface ImportLine {
  done: boolean;
  text: string;
}

const count = (n: number) => n.toLocaleString('en-US');

/**
 * What was read of one group. Stripe does not say how many objects an account has, so the share
 * is that of the months of history.
 */
export function importLine(part: ImportProgress['customers'], planned: boolean): ImportLine {
  if (!planned || part.months === 0) return { done: false, text: 'Starting' };
  if (part.months_done >= part.months) return { done: true, text: `${count(part.read)} read` };
  if (part.read === 0) return { done: false, text: 'Waiting' };
  const share = Math.floor((100 * part.months_done) / part.months);
  return { done: false, text: `${count(part.read)} read, ${String(share)}% of the history` };
}

export const importOf = (
  status: RevenueStatus | undefined,
  source: RevenueSourceSummary,
): ImportProgress | undefined => status?.imports?.find((i) => i.source_id === source.id);

/** How far one account's import is, in months read of all months. */
export function importShare(progress: ImportProgress | undefined): number | undefined {
  if (progress === undefined || !progress.planned) return undefined;
  const months = progress.customers.months + progress.payments.months;
  const done = progress.customers.months_done + progress.payments.months_done;
  return months === 0 ? undefined : Math.floor((100 * done) / months);
}

/** Whether the published numbers cover every account's whole first import. */
export function numbersReady(status: RevenueStatus | undefined): boolean {
  const through = Date.parse(status?.current_build?.data_through ?? '');
  const sources = status?.sources ?? [];
  return (
    sources.length > 0 &&
    sources.every((s) => s.last_backfill_at != null && Date.parse(s.last_backfill_at) <= through)
  );
}
