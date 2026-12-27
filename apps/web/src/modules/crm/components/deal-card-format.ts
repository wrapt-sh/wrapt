import { fmtN, moneyIn, perMonth } from '../format';
import type { DealCard, RevenueLine } from '../types';

/*
 * What the board card says (CC4b S2), kept apart from the markup so the rules can be tested and
 * reused by the column header. Dates are calendar days in the viewer's zone; the wording is the
 * mockup's `fmtDay` ("Today", "Tomorrow", "Wed, Oct 21", "Oct 28").
 */

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];

/** The calendar date (`YYYY-MM-DD`) of an instant in a zone. */
export function calendarDate(now: Date, zone: string): string {
  const parts = new Intl.DateTimeFormat('en-US', {
    timeZone: zone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).formatToParts(now);
  const part = (type: Intl.DateTimeFormatPartTypes) =>
    parts.find((p) => p.type === type)?.value ?? '';
  return `${part('year').padStart(4, '0')}-${part('month')}-${part('day')}`;
}

const utcDay = (iso: string): number => {
  const [y = 0, m = 1, d = 1] = iso.slice(0, 10).split('-').map(Number);
  return Date.UTC(y, m - 1, d);
};

/** Whole days from `today` to `iso` (negative when past). */
export const dayDiff = (iso: string, today: string): number =>
  Math.round((utcDay(iso) - utcDay(today)) / 86_400_000);

/** The mockup's `fmtDay`. */
export function fmtDay(iso: string, today: string): string {
  const n = dayDiff(iso, today);
  if (n === 0) return 'Today';
  if (n === -1) return 'Yesterday';
  if (n === 1) return 'Tomorrow';
  const at = new Date(utcDay(iso));
  const date = `${MONTHS[at.getUTCMonth()] ?? ''} ${String(at.getUTCDate())}`;
  return Math.abs(n) < 7 ? `${WEEKDAYS[at.getUTCDay()] ?? ''}, ${date}` : date;
}

export const NEXT_ACTION_LABEL = { follow_up: 'Follow-up', meeting: 'Meeting' } as const;

/** "Meeting · Tomorrow", or "Follow-up · overdue, Sun, Oct 18"; `late` is due today or earlier. */
export function nextActionText(
  action: NonNullable<DealCard['next_action']>,
  today: string,
): { text: string; late: boolean } {
  const label = NEXT_ACTION_LABEL[action.kind];
  if (!action.due) return { text: label, late: false };
  const n = dayDiff(action.due, today);
  return {
    text: `${label} · ${n < 0 ? 'overdue, ' : ''}${fmtDay(action.due, today)}`,
    late: n <= 0,
  };
}

/** Whole days since the deal entered its stage. */
export function daysInStage(card: Pick<DealCard, 'stage_entered_at'>, now: Date): number {
  return Math.max(0, Math.floor((now.getTime() - Date.parse(card.stage_entered_at)) / 86_400_000));
}

/** The counted unit's wording, from the pipeline's pricing rule (`unit_label`, `unit_label_plural`). */
export interface UnitLabel {
  singular: string;
  plural: string;
}

/** A card's value as the mockup's `crmValueLine` writes it: the basis, the amount and whether it was typed over the price. */
export interface ValueLine {
  /** "60 seats" (the unit comes from the pipeline), a plan's name when billed as one unit, or null. */
  basis: string | null;
  /** "$3,600/mo", "$2,500 one-time", or null when the deal has no value. */
  amount: string | null;
  /** The amount was typed over what the price gives. */
  overridden: boolean;
  /** What the price gives for an overridden amount: "$3,000/mo", or "no value". */
  computed: string;
}

type ValueCard = Pick<
  DealCard,
  | 'seats'
  | 'effective_quantity'
  | 'quantity'
  | 'price'
  | 'value_cents'
  | 'value_one_time_cents'
  | 'value_overridden'
  | 'computed_value_cents'
  | 'computed_one_time_cents'
>;

export function valueLine(card: ValueCard, unit?: UnitLabel, currency = 'USD'): ValueLine {
  // The server's effective quantity is what the value was evaluated at (a counted field other than
  // the seat count, a typed quantity); the others are for a card without one.
  const count = card.effective_quantity ?? card.quantity ?? card.seats ?? null;
  const plan = card.price?.quantity_one ? (card.price.nickname ?? card.price.product_name) : null;
  const basis =
    plan ??
    (count !== null && count > 0 && unit
      ? `${fmtN(count)} ${count === 1 ? unit.singular : unit.plural}`
      : null);
  const monthly = card.value_cents ?? null;
  const once = card.value_one_time_cents ?? null;
  const amount =
    monthly !== null
      ? perMonth(monthly, currency)
      : once !== null
        ? `${moneyIn(once, currency)} one-time`
        : null;
  const computedMonthly = card.computed_value_cents ?? null;
  const computedOnce = card.computed_one_time_cents ?? null;
  const computed =
    computedMonthly !== null
      ? perMonth(computedMonthly, currency)
      : computedOnce !== null
        ? `${moneyIn(computedOnce, currency)} one-time`
        : 'no value';
  return { basis, amount, overridden: card.value_overridden === true && amount !== null, computed };
}

/** "60 seats · $3,600/mo", "$5,000/mo", "$2,500 one-time" or "Size unknown". */
export function sizeText(card: ValueCard, unit?: UnitLabel, currency = 'USD'): string {
  const { basis, amount } = valueLine(card, unit, currency);
  return [basis, amount].filter((part) => part !== null).join(' · ') || 'Size unknown';
}

/** MRR the way the mockup writes it: "$1,440" (another currency: "1,440 EUR"). */
export function mrrText(line: Pick<RevenueLine, 'mrr_cents' | 'currency'>): string {
  const amount = fmtN(line.mrr_cents / 100);
  return line.currency === 'USD' ? `$${amount}` : `${amount} ${line.currency}`;
}

/** "24 paid seats · $1,440 MRR" (the mockup's card meta of a paying company). */
export function revenueMeta(line: RevenueLine): string {
  const mrr = `${mrrText(line)} MRR`;
  const seats = line.seats ?? null;
  if (seats === null) return mrr;
  return `${String(seats)} paid ${seats === 1 ? 'seat' : 'seats'} · ${mrr}`;
}

/** The column header's tooltip: "$5,100/mo · 1 card without a value". */
export function columnTooltip(
  column: {
    total_cents?: number | undefined;
    value_cents: number;
    without_value?: number | undefined;
  },
  currency = 'USD',
): string {
  const missing = column.without_value ?? 0;
  const total = perMonth(column.total_cents ?? column.value_cents, currency);
  return `${total} · ${String(missing)} ${missing === 1 ? 'card' : 'cards'} without a value`;
}
