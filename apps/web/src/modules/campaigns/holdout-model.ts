import type { Experiment, Holdout, LiftUnavailable } from './types';

/*
 * The pure side of the holdout and A/B link panel (CM7b T6; mockup `cpHoldout`, `cpHold`). The
 * bounds are CM7a's: audience 1..500 characters, size 1..50 percent, duration 1..365 days.
 */

/** The mockup's `signed`: a sign (a real minus for a loss) and `digits` decimals, as percent. */
export const signedPercent = (ratio: number, digits = 1): string =>
  `${ratio >= 0 ? '+' : '−'}${Math.abs(ratio * 100).toFixed(digits)}%`;

/** The text fields of the "Define holdout" dialog. */
export interface HoldoutForm {
  audience: string;
  size: string;
  days: string;
  note: string;
}

/** The dialog opens on the mockup's defaults: 10 percent for 30 days, the campaign's audience. */
export const blankHoldoutForm = (audience: string): HoldoutForm => ({
  audience,
  size: '10',
  days: '30',
  note: '',
});

const whole = (text: string, min: number, max: number): number | undefined => {
  const value = Number(text.trim());
  return text.trim() !== '' && Number.isInteger(value) && value >= min && value <= max
    ? value
    : undefined;
};

export type HoldoutParse = { ok: true; value: Holdout } | { ok: false; error: string };

/** Checks the form against the contract's bounds; the first wrong field is named. */
export function parseHoldoutForm(form: HoldoutForm): HoldoutParse {
  const audience = form.audience.trim();
  if (audience === '' || audience.length > 500)
    return { ok: false, error: 'Audience is 1 to 500 characters.' };
  const size = whole(form.size, 1, 50);
  if (size === undefined)
    return { ok: false, error: 'Size is a whole number of percent from 1 to 50.' };
  const days = whole(form.days, 1, 365);
  if (days === undefined)
    return { ok: false, error: 'Duration is a whole number of days from 1 to 365.' };
  const note = form.note.trim();
  return {
    ok: true,
    value: {
      audience,
      size_pct: size,
      duration_days: days,
      note: note === '' ? null : note,
    },
  };
}

/** `AB-n` in any case, as the upper-case key; anything else is `null`. */
export function parseAbKey(text: string): string | null {
  const match = /^ab-(\d+)$/i.exec(text.trim());
  return match ? `AB-${match[1] ?? ''}` : null;
}

/** A holdout, or a test the caller can read (`ab` is `null` when it is hidden). */
export const experimentLinked = (e: Experiment): boolean => Boolean(e.ab) || Boolean(e.holdout);

/** "Free users · 10% held out for 30 days · note". */
export function holdoutSummary(h: Holdout): string {
  const days = `${String(h.duration_days)} ${h.duration_days === 1 ? 'day' : 'days'}`;
  return `${h.audience} · ${String(h.size_pct)}% held out for ${days}${h.note ? ` · ${h.note}` : ''}`;
}

/** Why the lift is withheld, in words (CM7a 2.5 `lift_unavailable`); `null` is a holdout alone. */
export function liftUnavailableText(reason: LiftUnavailable | null): string {
  switch (reason) {
    case 'srm':
      return 'Lift withheld: sample ratio mismatch. The groups were not split as planned, so the figure cannot be trusted.';
    case 'multiple_treatments':
      return 'Lift withheld: the test has more than one treatment, so there is no single comparison.';
    case 'no_primary_metric':
      return 'Lift withheld: the test has no primary metric.';
    case 'no_results':
      return 'No lift yet: the test has no results yet.';
    case null:
      return 'No lift yet: the comparison has not produced a result.';
  }
}
