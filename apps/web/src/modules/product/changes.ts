import { effectText } from './format';
import type { Annotation, ImpactReadout, ImpactStatus, MetricFormat } from './types';

/*
 * The text rules of the Changes tab (DT6a H1): UTC dates, the source line and the readout words.
 * Everything here is UTC, like the server's buckets.
 */

export type AnnotationKind = Annotation['kind'];

export const KINDS: readonly { value: AnnotationKind; label: string }[] = [
  { value: 'release', label: 'Release' },
  { value: 'experiment', label: 'Experiment' },
  { value: 'flag', label: 'Flag' },
  { value: 'campaign', label: 'Campaign' },
  { value: 'incident', label: 'Incident' },
  { value: 'data', label: 'Data' },
];

export const RESTRICTED_LABEL = 'Restricted change';

const DAY = new Intl.DateTimeFormat('en-US', {
  timeZone: 'UTC',
  month: 'short',
  day: 'numeric',
  year: 'numeric',
});
const MONTH_DAY = new Intl.DateTimeFormat('en-US', {
  timeZone: 'UTC',
  month: 'short',
  day: 'numeric',
});

/** `Oct 5, 2026`. */
export const dayText = (iso: string): string => DAY.format(new Date(iso));

/** `Oct 5, 2026 · 09:30 UTC`: manual changes carry a time of day. */
export const dayTimeText = (iso: string): string =>
  `${dayText(iso)} · ${new Date(iso).toISOString().slice(11, 16)} UTC`;

/** A change's start (and end), with the time of day for the manual ones. */
export function whenText(a: Pick<Annotation, 'at' | 'ends_at' | 'source'>): string {
  const text = a.source === 'manual' ? dayTimeText : dayText;
  return a.ends_at ? `${text(a.at)} to ${text(a.ends_at)}` : text(a.at);
}

/** `Aug 31 to Sep 28, 2026`; both years when they differ. */
export function windowText(from: string, to: string): string {
  const sameYear = new Date(from).getUTCFullYear() === new Date(to).getUTCFullYear();
  return `${sameYear ? MONTH_DAY.format(new Date(from)) : dayText(from)} to ${dayText(to)}`;
}

const ORIGIN: Record<Annotation['origin'], string> = {
  app_version: 'release',
  task: 'task',
  campaign: 'campaign',
  manual: 'manual',
};

/** The part of "Automatic · release" after the dot. */
export const originText = (origin: Annotation['origin']): string => ORIGIN[origin];

const STATUS: Record<ImpactStatus, string> = {
  pending: 'Pending',
  provisional: 'Provisional',
  final: 'Final',
  insufficient_data: 'Insufficient data',
  confounded: 'Confounded',
};
export const statusText = (status: ImpactStatus): string => STATUS[status];

/** `+4.2 pp [+2.6 pp, +5.8 pp]`, or `undefined` when the readout has no numbers. */
export function intervalText(
  format: MetricFormat,
  r: Pick<ImpactReadout, 'estimate' | 'ci_low' | 'ci_high' | 'status'>,
): string | undefined {
  if (r.status === 'pending' || r.status === 'insufficient_data' || r.estimate == null)
    return undefined;
  const range =
    r.ci_low != null && r.ci_high != null
      ? ` [${effectText(format, r.ci_low)}, ${effectText(format, r.ci_high)}]`
      : '';
  return `${effectText(format, r.estimate)}${range}`;
}

/** `traffic mix changed: country`, `confounded`; `worth_ab_test` is a link and has no text. */
export function flagLabel(flag: string): string | undefined {
  if (flag === 'worth_ab_test') return undefined;
  if (flag.startsWith('traffic_mix_changed')) {
    const dimension = flag.split(':')[1];
    return dimension ? `traffic mix changed: ${dimension}` : 'traffic mix changed';
  }
  return flag.replaceAll('_', ' ');
}
