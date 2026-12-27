import { Checkbox, cn, Pill } from '@wrapt/ui';
import { Fragment } from 'react';
import { Panel, TD, TH } from '@/shell/sdk';
import type { CatalogPrice, PricingRule } from '../pricing-api';
import {
  isQuantityOne,
  isSelected,
  offersWholeProduct,
  priceName,
  priceText,
  setQuantityOne,
  togglePrice,
  toggleProduct,
  whyNot,
} from './offer-model';

const SELECT =
  'h-control w-auto min-w-0 rounded-sm border border-line-control bg-surface px-2 text-md text-fg disabled:opacity-50';

interface Group {
  id: string;
  name: string;
  prices: CatalogPrice[];
}

/** The catalog's prices by product, in catalog order. */
function groupsOf(prices: readonly CatalogPrice[]): Group[] {
  const groups: Group[] = [];
  for (const price of prices) {
    const found = groups.find((g) => g.id === price.product_id);
    if (found) found.prices.push(price);
    else groups.push({ id: price.product_id, name: price.product_name, prices: [price] });
  }
  return groups;
}

/**
 * "Offered prices" (`adminCrmBody`): the catalog's products and prices from Revenue, each price with
 * what Stripe bills and the quantity basis. A product's box offers every eligible price, later ones
 * too; a price's box offers just it. Prices that cannot be offered are listed under their product
 * with the reason. Everything edits the draft rule; nothing is saved here.
 */
export function OfferTable({
  prices,
  rule,
  currency,
  onChange,
}: {
  prices: readonly CatalogPrice[];
  rule: PricingRule;
  currency: string;
  onChange: (offer: NonNullable<PricingRule['offer']>) => void;
}) {
  const offer = rule.offer ?? [];
  const labels = { unit: rule.unit_label, units: rule.unit_label_plural };
  return (
    <Panel
      title="Offered prices"
      note={`Active, recurring prices in ${currency} are offered; tick a product for all of them`}
    >
      <div className="-mx-1 overflow-x-auto">
        <table className="w-full border-collapse text-left">
          <thead>
            <tr>
              <th className={TH}>Price</th>
              <th className={TH}>What Stripe bills</th>
              <th className={TH}>Quantity</th>
            </tr>
          </thead>
          <tbody>
            {groupsOf(prices).map((group) => {
              const eligible = group.prices.filter((p) => whyNot(p, rule, currency) === null);
              const blocked = group.prices.filter((p) => whyNot(p, rule, currency) !== null);
              const allOn = eligible.length > 0 && eligible.every((p) => isSelected(offer, p));
              const some = eligible.some((p) => isSelected(offer, p));
              return (
                <Fragment key={group.id}>
                  <tr className="bg-sunken">
                    <td colSpan={3} className="px-2.5 py-2">
                      <label className="inline-flex items-center gap-2 font-semibold">
                        <Checkbox
                          checked={allOn}
                          indeterminate={some && !allOn}
                          disabled={eligible.length === 0}
                          aria-label={`Offer all prices of ${group.name}`}
                          onCheckedChange={() => {
                            onChange(toggleProduct(offer, group.id, eligible));
                          }}
                        />
                        {group.name}
                      </label>{' '}
                      <span className="font-normal text-fg-3">
                        {offersWholeProduct(offer, group.id)
                          ? 'All eligible prices, including ones added later'
                          : some
                            ? 'Some prices'
                            : 'Not offered'}
                      </span>
                    </td>
                  </tr>
                  {eligible.map((price) => {
                    const on = isSelected(offer, price);
                    const one = isQuantityOne(offer, price);
                    const name = priceName(price);
                    return (
                      <tr key={price.price_id} className="group/row">
                        <td className={TD}>
                          <label className="inline-flex items-center gap-2">
                            <Checkbox
                              checked={on}
                              aria-label={`Offer ${name}`}
                              onCheckedChange={() => {
                                onChange(togglePrice(offer, price, eligible));
                              }}
                            />
                            {name}
                          </label>
                          {price.lookup_key ? (
                            <div className="ml-6 font-mono text-[11px] text-fg-3">
                              {price.lookup_key}
                            </div>
                          ) : null}
                        </td>
                        <td className={TD}>{priceText(price, labels, one)}</td>
                        <td className={TD}>
                          {price.price_type === 'one_time' ? (
                            <span className="text-fg-3">One time, not in MRR</span>
                          ) : (
                            <select
                              className={SELECT}
                              aria-label={`Quantity of ${name}`}
                              disabled={!on}
                              value={one ? 'one' : 'field'}
                              onChange={(event) => {
                                onChange(
                                  setQuantityOne(
                                    offer,
                                    price,
                                    event.target.value === 'one',
                                    eligible,
                                  ),
                                );
                              }}
                            >
                              <option value="field">Per {rule.unit_label} (counted field)</option>
                              <option value="one">One unit (a plan)</option>
                            </select>
                          )}
                        </td>
                      </tr>
                    );
                  })}
                  {blocked.map((price) => (
                    <tr key={price.price_id} className="group/row text-fg-3">
                      <td className={cn(TD, 'pl-8')}>{priceName(price)}</td>
                      <td className={TD}>{priceText(price, labels, false)}</td>
                      <td className={TD}>
                        <Pill>{whyNot(price, rule, currency)}</Pill>
                      </td>
                    </tr>
                  ))}
                </Fragment>
              );
            })}
          </tbody>
        </table>
      </div>
    </Panel>
  );
}
