import { Button, Icon, Input, Pill } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Pencil } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { usePluginEnabled } from '@/shell/sdk';
import { fieldsQuery, patchDeal } from '../api';
import { billsLine, fmtN, moneyIn, perMonth } from '../format';
import {
  catalogFailure,
  catalogPricesQuery,
  pickPrice,
  pricingProblem,
  resetValue,
  setQuantity,
  type CatalogPrice,
  type DealPriceView,
  type PricingOffer,
  type PricingRule,
} from '../pricing-api';
import type { Deal, Pipeline } from '../types';
import { useProjectCurrency } from '../use-project-currency';
import { Dsec } from './Dsec';
import { PricePicker, type PickerGroup } from './PricePicker';

/*
 * The deal drawer's "Deal value" section (CP2 T3, ADR-0111; mockup `crmDealSection`, `crmBillLine`
 * and `crmValueLine`). It shows what the server computed and edits through the deal patch: the
 * Stripe price and the quantity, the value with its mark, an override and "Reset to computed". The
 * web computes no value. A one-time amount is its own figure and never a monthly one.
 */

/** The rule of a pipeline that has none yet: no offered prices. */
const NO_RULE: PricingRule = {
  mode: 'stripe',
  offer: [],
  unit_label: 'unit',
  unit_label_plural: 'units',
};

/** The offer entry that covers a price: its own entry first, then its product's open entry. */
const offerOf = (
  offers: readonly PricingOffer[],
  price: { price_id: string; product_id: string },
): PricingOffer | undefined =>
  offers.find((o) => o.price_id === price.price_id) ??
  offers.find((o) => (o.price_id ?? null) === null && o.product_id === price.product_id);

const labelOf = (price: { nickname?: string | null | undefined; product_name: string }): string =>
  price.nickname ?? price.product_name;

/**
 * The picker's groups: the offered prices by product in the order of the rule's offer, then the
 * deal's own price when the offer no longer carries it (archived or removed), so it stays visible.
 */
export function pickerGroups(
  rule: PricingRule,
  catalog: readonly CatalogPrice[],
  own: DealPriceView | null | undefined,
): PickerGroup[] {
  const offers = rule.offer ?? [];
  const offered = catalog.filter((p) => (p.not_offered ?? null) === null && offerOf(offers, p));
  const groups = new Map<string, { name: string; options: { id: string; label: string }[] }>();
  for (const offer of offers) {
    if (groups.has(offer.product_id)) continue;
    const prices = offered.filter((p) => p.product_id === offer.product_id);
    const first = prices[0];
    if (!first) continue;
    groups.set(offer.product_id, {
      name: first.product_name,
      options: prices.map((p) => ({ id: p.price_id, label: labelOf(p) })),
    });
  }
  if (own && !offered.some((p) => p.price_id === own.price_id)) {
    const group = groups.get(own.product_id) ?? { name: own.product_name, options: [] };
    group.options = [
      ...group.options,
      {
        id: own.price_id,
        label: `${labelOf(own)}${own.active_in_stripe ? '' : ' (archived in Stripe)'}`,
      },
    ];
    groups.set(own.product_id, group);
  }
  return Array.from(groups, ([product, { name, options }]) => ({ product, name, options }));
}

/** The mockup's `.kv` key: 130 px grid column, `--fg-3`. */
const Key = ({ children }: { children: ReactNode }) => (
  <span className="text-fg-3">{children}</span>
);

/** A whole number of dollars or cents-and-dollars the viewer typed, in minor units; null when it is not an amount. */
export function dollarsToCents(text: string): number | null {
  const clean = text.replace(/[$,\s]/g, '');
  if (!/^\d+(\.\d{1,2})?$/.test(clean)) return null;
  return Math.round(Number(clean) * 100);
}

export function DealValue({
  deal,
  pipeline,
}: {
  deal: Deal | undefined;
  pipeline: Pipeline | undefined;
}) {
  if (!deal || !pipeline) return null;
  return <DealValueSection deal={deal} pipeline={pipeline} />;
}

function DealValueSection({ deal, pipeline }: { deal: Deal; pipeline: Pipeline }) {
  const rule = pipeline.pricing ?? NO_RULE;
  const manual = rule.mode === 'manual';
  const open = deal.status === 'open';
  const currency = useProjectCurrency();
  const revenue = usePluginEnabled('revenue');
  const counted = rule.counted_field ?? undefined;
  const fields = useQuery({ ...fieldsQuery(counted?.entity ?? 'company'), enabled: !manual });
  const fieldLabel =
    (counted ? fields.data?.find((f) => f.key === counted.key)?.label : undefined) ??
    'the counted field';
  const catalog = useQuery({
    ...catalogPricesQuery(
      { currency, include_one_time: rule.include_one_time === true },
      { quiet: true },
    ),
    enabled: !manual && open && revenue,
  });
  const run = useMutation({ mutationFn: (op: () => Promise<unknown>) => op() });
  const [typing, setTyping] = useState<string | null>(null);
  const problem = run.isError ? pricingProblem(run.error).messages.join(' ') : typing;
  const busy = run.isPending;
  const send = (op: () => Promise<unknown>) => {
    setTyping(null);
    run.mutate(op);
  };

  const price = deal.price ?? null;
  const groups = pickerGroups(rule, catalog.data ?? [], price);
  const oneTime = price?.price_type === 'one_time';
  const quantityOne = price?.quantity_one === true;
  const monthly = deal.value_cents ?? null;
  const once = deal.value_one_time_cents ?? null;
  const hasValue = monthly !== null || once !== null;
  const shownQuantity = deal.quantity ?? deal.effective_quantity ?? null;

  const bill = price
    ? billsLine(price, {
        quantity: deal.effective_quantity,
        billedCents: deal.billed_cents,
        monthlyCents: deal.computed_value_cents,
        quantityOne,
      })
    : null;

  const summary = manual
    ? 'Typed on each deal'
    : `Stripe prices: ${String(catalog.data ? countOffered(rule, catalog.data) : 0)} offered, quantity from ${fieldLabel}, monthly recurring value`;

  const computed = once !== null ? deal.computed_one_time_cents : deal.computed_value_cents;
  const computedText =
    computed === null || computed === undefined
      ? 'no value'
      : once !== null
        ? moneyIn(computed, currency)
        : perMonth(computed, currency);
  const amount =
    once !== null ? (
      <>
        <b>{moneyIn(once, currency)}</b> one-time
      </>
    ) : monthly === null ? (
      <b>–</b>
    ) : (
      <b>{perMonth(monthly, currency)}</b>
    );
  // Only a priced deal has something to override. A value typed on a deal with no price is its
  // value, as on a manual pipeline: there is no price to reset it to.
  const overridden = deal.value_overridden === true;
  const typedValue = manual || price === null;
  const [edited, setEdited] = useState(false);

  const commitQuantity = (text: string) => {
    const value = text.trim();
    if (value === '') {
      if (deal.quantity != null) send(() => setQuantity(deal.key, null, deal.version));
      return;
    }
    if (!/^\d+$/.test(value)) {
      setTyping('A quantity is a whole number.');
      return;
    }
    const next = Number(value);
    if (next === shownQuantity) return;
    send(() => setQuantity(deal.key, next, deal.version));
  };
  const commitValue = (text: string) => {
    if (text.trim() === '') {
      // Emptying a field the user typed in takes the override away; tabbing through an empty one does nothing.
      if (edited && overridden) send(() => resetValue(deal.key, deal.version));
      setEdited(false);
      return;
    }
    setEdited(false);
    const cents = dollarsToCents(text);
    if (cents === null) {
      setTyping('Type an amount, such as 4,000.');
      return;
    }
    send(() => patchDeal(deal.key, { value_cents: cents }, deal.version));
  };

  const caption =
    deal.quantity != null
      ? 'Typed on the deal'
      : shownQuantity === null
        ? `${fieldLabel} is empty`
        : `From ${fieldLabel}`;
  const probability = rule.stage_probabilities?.[deal.stage];
  const weighted = deal.weighted_value_cents ?? null;
  const unavailable =
    !manual && open && catalog.isError && catalogFailure(catalog.error) !== 'other';

  return (
    <Dsec title="Deal value">
      <div className="grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-[12.5px]">
        <Key>Pricing</Key>
        <span>{summary}</span>

        {!manual && open ? (
          <>
            <Key>Stripe price</Key>
            <span className="flex flex-wrap items-center gap-2">
              <PricePicker
                value={price?.price_id ?? ''}
                groups={groups}
                noneLabel="No price (manual value)"
                disabled={busy || !revenue}
                onChange={(id) => {
                  send(() => pickPrice(deal.key, id === '' ? null : id, deal.version));
                }}
              />
              {!revenue ? (
                <span role="status" className="text-fg-3">
                  Revenue is not enabled, so prices are unavailable
                </span>
              ) : unavailable ? (
                <span role="status" className="text-fg-3">
                  Prices unavailable, try again
                </span>
              ) : null}
              {price && !price.active_in_stripe ? (
                <span role="status" aria-label="Archived in Stripe" className="text-fg-3">
                  Archived in Stripe. The deal keeps this price.
                </span>
              ) : null}
            </span>
          </>
        ) : price ? (
          <>
            <Key>Stripe price</Key>
            <span>{labelOf(price)}</span>
          </>
        ) : null}

        {!manual && open && !quantityOne && !oneTime ? (
          <>
            <Key>Quantity</Key>
            <span className="inline-flex items-center gap-2">
              <Input
                key={`${String(deal.version)}-q`}
                aria-label="Quantity"
                inputMode="numeric"
                className="w-[90px] font-mono"
                defaultValue={shownQuantity === null ? '' : String(shownQuantity)}
                placeholder={rule.unit_label_plural}
                disabled={busy}
                onBlur={(event) => {
                  commitQuantity(event.currentTarget.value);
                }}
                onKeyDown={(event) => {
                  if (event.key === 'Enter') event.currentTarget.blur();
                }}
              />
              <span className="text-fg-3">{caption}</span>
              {deal.quantity != null ? (
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={busy}
                  onClick={() => {
                    send(() => setQuantity(deal.key, null, deal.version));
                  }}
                >
                  Use the field
                </Button>
              ) : null}
            </span>
          </>
        ) : null}

        {bill ? (
          <>
            <Key>Stripe bills</Key>
            <span className="font-mono">{bill}</span>
          </>
        ) : null}

        <Key>Value</Key>
        <span className="inline-flex flex-wrap items-center gap-2">
          {overridden ? (
            <span
              className="inline-flex items-center gap-[3px] text-accent-ink"
              title={`Overridden. The price gives ${computedText}.`}
            >
              <Icon icon={Pencil} size={11} />
              <span>{amount}</span>
            </span>
          ) : (
            <span>{amount}</span>
          )}
          {overridden ? (
            <>
              <Pill variant="accent">Overridden</Pill>
              <span className="text-fg-3">The price gives {computedText}</span>
              {open ? (
                <Button
                  size="sm"
                  disabled={busy}
                  onClick={() => {
                    send(() => resetValue(deal.key, deal.version));
                  }}
                >
                  Reset to computed
                </Button>
              ) : null}
            </>
          ) : manual ? null : price ? (
            <Pill>From Stripe</Pill>
          ) : hasValue ? (
            <Pill>Manual value</Pill>
          ) : null}
        </span>

        {open ? (
          <>
            <Key>{typedValue ? 'Set value' : 'Override'}</Key>
            <span>
              <Input
                key={`${String(deal.version)}-v`}
                aria-label={typedValue ? 'Deal value' : 'Override the value'}
                inputMode="decimal"
                className="w-[110px] font-mono"
                placeholder={typedValue ? 'Value' : 'Override'}
                disabled={busy}
                onChange={() => {
                  setEdited(true);
                }}
                onBlur={(event) => {
                  commitValue(event.currentTarget.value);
                }}
                onKeyDown={(event) => {
                  if (event.key === 'Enter') event.currentTarget.blur();
                }}
              />
            </span>
          </>
        ) : null}

        {open && probability !== undefined ? (
          <>
            <Key>Win probability</Key>
            <span>
              {`${fmtN(probability)}% at ${deal.stage_name}`}
              {weighted === null ? null : (
                <>
                  {' · '}
                  <b className="font-semibold">{perMonth(weighted, currency)}</b>{' '}
                  <span className="text-fg-3">weighted</span>
                </>
              )}
            </span>
          </>
        ) : null}
      </div>
      {problem ? (
        <p role="alert" className="text-sm text-bad-ink">
          {problem}
        </p>
      ) : null}
    </Dsec>
  );
}

/** How many catalog prices the rule offers (the summary's "N offered"). */
function countOffered(rule: PricingRule, catalog: readonly CatalogPrice[]): number {
  const offers = rule.offer ?? [];
  return catalog.filter((p) => (p.not_offered ?? null) === null && offerOf(offers, p)).length;
}
