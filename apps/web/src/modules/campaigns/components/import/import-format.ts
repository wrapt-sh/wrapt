import type { PillVariant as UiPillVariant } from '@wrapt/ui';
import { formatDay } from '../../model';
import type { PillVariant, StatusPill } from '../../import-model';

/*
 * Small text and style helpers of the Ad import screens. Pure: no React, no requests.
 */

const DAY_MS = 86_400_000;
const utcDay = (iso: string): number => Date.parse(`${iso.slice(0, 10)}T00:00:00Z`);

/** "today", "yesterday" or "N days ago" for a day or an instant (UTC dates, as the server's). */
export function relativeDay(iso: string, now: Date = new Date()): string {
  if (Number.isNaN(now.getTime())) return '';
  const days = Math.round((utcDay(now.toISOString()) - utcDay(iso)) / DAY_MS);
  if (Number.isNaN(days) || days <= 0) return 'today';
  return days === 1 ? 'yesterday' : `${String(days)} days ago`;
}

/** "Oct 18" for a day or an instant. */
export const dayText = (iso: string): string => formatDay(iso.slice(0, 10));

/** "October" for `YYYY-MM`; the text itself when it is not a month. */
export function monthName(month: string): string {
  const match = /^(\d{4})-(\d{2})/.exec(month);
  if (match === null) return month;
  const date = new Date(Date.UTC(Number(match[1]), Number(match[2]) - 1, 1));
  return date.toLocaleString('en-US', { month: 'long', timeZone: 'UTC' });
}

export const plural = (n: number, one: string, many: string): string =>
  `${String(n)} ${n === 1 ? one : many}`;

/** The shared pill's variant and extra class for the model's status variant. */
export const PILL_STYLE: Readonly<
  Record<PillVariant, { variant: UiPillVariant; className?: string }>
> = {
  run: { variant: 'run' },
  draft: { variant: 'draft' },
  reauth: { variant: 'idle' },
  bad: { variant: 'neutral', className: 'text-bad-ink' },
};

/** The UI pill props for a status pill of the model. */
export const pillStyleOf = (pill: StatusPill): { variant: UiPillVariant; className?: string } =>
  PILL_STYLE[pill.variant];
