/** The mockup's `money`: `$21.6k` from 10,000 up, grouped dollars below. */
export function money(dollars: number): string {
  return dollars >= 10_000
    ? `$${(dollars / 1000).toFixed(1).replace(/\.0$/, '')}k`
    : `$${dollars.toLocaleString('en-US')}`;
}

const SYMBOLS: Readonly<Record<string, string>> = { USD: '$', EUR: '€', GBP: '£' };

/**
 * Money in a currency (ADR-0111: the pipeline's or the price's currency, never a fixed `$`): `$4,250`,
 * `$21.6k` (with `short`, from 10,000 up), `€55.50`, `CHF 12`. Whole amounts have no decimals.
 */
export function moneyIn(cents: number, currency = 'USD', short = false): string {
  const code = currency.toUpperCase();
  const symbol = SYMBOLS[code] ?? `${code} `;
  const dollars = Math.abs(cents) / 100;
  const sign = cents < 0 ? '-' : '';
  if (short && dollars >= 10_000)
    return `${sign}${symbol}${(dollars / 1000).toFixed(1).replace(/\.0$/, '')}k`;
  const text = Number.isInteger(dollars)
    ? dollars.toLocaleString('en-US')
    : dollars.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
  return `${sign}${symbol}${text}`;
}

/** A monthly (MRR) figure: `$4,250/mo`. Every recurring value is normalised to a month. */
export const perMonth = (cents: number, currency = 'USD', short = false): string =>
  `${moneyIn(cents, currency, short)}/mo`;

/** The totals of the open deals the page header and the Home tile write (`PipelineSummary` figures). */
export interface PipelineTotals {
  open: number;
  totalCents: number;
  weightedCents: number;
  oneTimeCents: number;
}

/**
 * The page header's sub line (mockup `crmHeader`): "7 open deals · $21.6k/mo · $9.4k/mo weighted ·
 * $2,500 one-time". The one-time part is left out at zero. No unit word: the line holds for any
 * pricing rule and currency.
 */
export function pipelineHeader(totals: PipelineTotals, currency = 'USD'): string {
  const parts = [
    `${String(totals.open)} open ${totals.open === 1 ? 'deal' : 'deals'}`,
    perMonth(totals.totalCents, currency, true),
    `${perMonth(totals.weightedCents, currency, true)} weighted`,
  ];
  if (totals.oneTimeCents > 0)
    parts.push(`${moneyIn(totals.oneTimeCents, currency, true)} one-time`);
  return parts.join(' · ');
}

/** What the "Stripe bills" line needs of a price: the fields of a deal's price snapshot. */
export interface BillsPrice {
  price_type: string;
  billing_scheme: string;
  currency: string;
  interval?: string | null | undefined;
  interval_count?: number | null | undefined;
  tiers_mode?: string | null | undefined;
  unit_amount_decimal?: string | null | undefined;
  quantity_one?: boolean | undefined;
  tiers?:
    | readonly {
        up_to?: number | null | undefined;
        unit_amount_decimal?: string | null | undefined;
        flat_amount_decimal?: string | null | undefined;
      }[]
    | undefined;
  transform_quantity?: { divide_by: number; round: string } | null | undefined;
}

/**
 * The "Stripe bills" line of the deal drawer: "$600 × 85 = $51,000 per year, $4,250/mo". It only
 * writes what the server computed (`billed_cents`, `effective_quantity`, the monthly value) with
 * the price's own tiers and interval; the web computes no value. `null` when nothing was billed.
 */
export function billsLine(
  price: BillsPrice,
  o: {
    quantity: number | null | undefined;
    billedCents: number | null | undefined;
    monthlyCents?: number | null | undefined;
    quantityOne?: boolean | undefined;
  },
): string | null {
  const { billedCents, quantity } = o;
  if (
    billedCents === null ||
    billedCents === undefined ||
    quantity === null ||
    quantity === undefined
  )
    return null;
  const cur = price.currency;
  const billed = moneyIn(billedCents, cur);
  if (price.price_type === 'one_time') return `${billed} once`;
  const unit = (decimal: string | null | undefined): string => moneyIn(Number(decimal ?? 0), cur);
  let how = '';
  const transform = price.transform_quantity;
  if (price.billing_scheme === 'tiered') {
    const tiers = price.tiers ?? [];
    const tier = tiers.find(
      (t) => t.up_to === null || t.up_to === undefined || quantity <= t.up_to,
    );
    const flat = (t: { flat_amount_decimal?: string | null | undefined } | undefined): boolean =>
      Number(t?.flat_amount_decimal ?? 0) > 0;
    if (price.tiers_mode === 'graduated') {
      // Every tier the quantity reaches contributes its flat amount, so any one is named.
      let floor = 0;
      let flats = false;
      for (const t of tiers) {
        if (quantity > floor && flat(t)) flats = true;
        if (t.up_to === null || t.up_to === undefined) break;
        floor = t.up_to;
      }
      how = flats ? 'brackets and flat amounts added up = ' : 'brackets added up = ';
    } else {
      const flatText = flat(tier) ? ` + ${unit(tier?.flat_amount_decimal)} flat` : '';
      how = `${fmtN(quantity)} at ${unit(tier?.unit_amount_decimal)} each${flatText} = `;
    }
  } else if (transform) {
    how = `${fmtN(quantity)} in packs of ${String(transform.divide_by)}, rounded ${transform.round}, at ${unit(price.unit_amount_decimal)} a pack = `;
  } else if (!(o.quantityOne ?? price.quantity_one ?? false)) {
    how = `${unit(price.unit_amount_decimal)} × ${fmtN(quantity)} = `;
  }
  const count = price.interval_count ?? 1;
  const interval = price.interval ?? 'month';
  const per = `${count > 1 ? `${String(count)} ` : ''}${interval}${count > 1 ? 's' : ''}`;
  const monthly =
    (interval === 'month' && count === 1) || o.monthlyCents == null
      ? ''
      : `, ${perMonth(o.monthlyCents, cur)}`;
  return `${how}${billed} per ${per}${monthly}`;
}

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];

const utcDay = (iso: string): number => {
  const [y = 1970, m = 1, d = 1] = iso.slice(0, 10).split('-').map(Number);
  return Date.UTC(y, m - 1, d);
};

/** Today as `YYYY-MM-DD` in the viewer's time zone. */
export function todayIso(now: Date = new Date()): string {
  const month = String(now.getMonth() + 1).padStart(2, '0');
  const day = String(now.getDate()).padStart(2, '0');
  return `${String(now.getFullYear())}-${month}-${day}`;
}

/** The mockup's `dayDiff`: whole days from `today` to the date (negative is overdue). */
export function dayDiff(iso: string, today: string = todayIso()): number {
  return Math.round((utcDay(iso) - utcDay(today)) / 86_400_000);
}

/** The mockup's `fmtDate`: "Oct 21". */
export function fmtDate(iso: string): string {
  const d = new Date(utcDay(iso));
  return `${MONTHS[d.getUTCMonth()] ?? ''} ${String(d.getUTCDate())}`;
}

/** The mockup's `fmtDay`: Today, Yesterday, Tomorrow, "Wed, Oct 21" inside a week, else "Oct 21". */
export function fmtDay(iso: string, today: string = todayIso()): string {
  const n = dayDiff(iso, today);
  if (n === 0) return 'Today';
  if (n === -1) return 'Yesterday';
  if (n === 1) return 'Tomorrow';
  if (Math.abs(n) < 7)
    return `${WEEKDAYS[new Date(utcDay(iso)).getUTCDay()] ?? ''}, ${fmtDate(iso)}`;
  return fmtDate(iso);
}

/** The mockup's `fmtN`: grouped integer. */
export function fmtN(n: number): string {
  return new Intl.NumberFormat('en-US').format(Math.round(n));
}

/** The date `n` days after `iso` (`YYYY-MM-DD`). */
export function addDays(iso: string, n: number): string {
  const d = new Date(utcDay(iso));
  d.setUTCDate(d.getUTCDate() + n);
  return d.toISOString().slice(0, 10);
}

/** An action is late when its day is before today (the mockup's `late`). */
export const isOverdue = (due: string | null | undefined, today: string = todayIso()): boolean =>
  due !== null && due !== undefined && dayDiff(due, today) < 0;
