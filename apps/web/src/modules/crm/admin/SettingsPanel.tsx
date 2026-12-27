import { buttonVariants, Input, Pill, SegmentedControl } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import type { ReactNode } from 'react';
import { Panel } from '@/shell/sdk';
import type { CatalogFailure, PricingRule } from '../pricing-api';
import { syncedAt, type RevenueSource } from './sources';

/** The mockup's `.select` on the CRM admin screens. */
export const SELECT =
  'h-control w-auto min-w-0 rounded-sm border border-line-control bg-surface px-2 text-md text-fg disabled:opacity-50';

/** The mockup's `.set-row`: a label and its hint on the left, the control on the right. */
export function SettingRow({
  label,
  hint,
  children,
}: {
  label: string;
  hint: string;
  children: ReactNode;
}) {
  return (
    <div className="flex items-center justify-between gap-6 border-t border-line py-3 first:border-t-0 first:pt-0 max-[720px]:flex-col max-[720px]:items-start max-[720px]:gap-2">
      <div className="min-w-0">
        <div className="mb-0.5 font-medium">{label}</div>
        <div className="text-fg-3">{hint}</div>
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

const openRevenue = buttonVariants({ variant: 'ghost', size: 'sm' });

export interface FieldOption {
  // A saved rule may count a person field (the API allows it); the picker offers company and deal fields.
  entity: 'company' | 'deal' | 'person';
  key: string;
  label: string;
}

/**
 * "Pipeline pricing" (`adminCrmBody`, first panel): where prices come from, the Stripe account read
 * from Revenue, the counted field and its unit label, one-time prices and the monthly normalisation
 * (the currency has its own panel, `CurrencyPanel`). Every control edits the draft rule. Without a Stripe source the account row says
 * so and links to Revenue; the rest of the screen still works.
 */
export function SettingsPanel({
  name,
  rule,
  source,
  catalog,
  revenue = true,
  fields,
  onChange,
}: {
  name: string;
  rule: PricingRule;
  source: RevenueSource | undefined;
  /** What the catalog read said: `no_source` means no Stripe account is connected. */
  catalog: CatalogFailure | 'ok' | 'loading';
  /** Whether the Revenue plugin is enabled; off, the account row says so and links nowhere. */
  revenue?: boolean;
  fields: readonly FieldOption[];
  onChange: (next: PricingRule) => void;
}) {
  const stripe = rule.mode === 'stripe';
  const synced = syncedAt(source);
  const counted = rule.counted_field
    ? `${rule.counted_field.entity}:${rule.counted_field.key}`
    : '';
  return (
    <Panel title="Pipeline pricing" note={`${name} · admins only`}>
      <div className="flex flex-col">
        <SettingRow
          label="Where prices come from"
          hint="The Stripe account connected to this project in Revenue. Prices are never typed here; a deal without a price takes a typed value."
        >
          <SegmentedControl
            label="Where prices come from"
            value={rule.mode}
            options={[
              { value: 'stripe', label: 'Stripe prices' },
              { value: 'manual', label: 'Manual' },
            ]}
            onValueChange={(mode) => {
              onChange({ ...rule, mode });
            }}
          />
        </SettingRow>
        {stripe ? (
          <SettingRow
            label="Stripe account"
            hint="Read from Revenue, which syncs products and prices. A price that changes or is archived in Stripe follows here."
          >
            {!revenue ? (
              <span className="text-fg-3">Revenue is not enabled</span>
            ) : catalog === 'no_source' ? (
              <span className="inline-flex flex-wrap items-center gap-2">
                <span className="text-fg-3">No Stripe account is connected</span>
                <Link to="/revenue" className={openRevenue}>
                  Connect Stripe in Revenue
                </Link>
              </span>
            ) : (
              <span className="inline-flex flex-wrap items-center gap-2">
                {source ? <b className="font-semibold">{source.label}</b> : null}
                <Pill variant={source && source.status !== 'active' ? 'draft' : 'ship'}>
                  {source && source.status === 'paused'
                    ? 'Paused'
                    : source && source.status === 'invalid_credentials'
                      ? 'Needs attention'
                      : 'Connected'}
                </Pill>
                {synced === null ? null : <span className="text-fg-3">synced {synced}</span>}
                <Link to="/revenue" className={openRevenue}>
                  Open Revenue
                </Link>
              </span>
            )}
          </SettingRow>
        ) : (
          <SettingRow
            label="Deal values"
            hint="Each deal’s value is typed on the deal. Totals add the typed values."
          >
            <span className="text-fg-3">Nothing to configure</span>
          </SettingRow>
        )}
        {stripe ? (
          <>
            <SettingRow
              label="Counted field"
              hint="A numeric field that is the default quantity of a deal. A deal can type its own quantity."
            >
              <select
                className={SELECT}
                aria-label="Counted field"
                value={counted}
                onChange={(event) => {
                  const chosen = fields.find((f) => `${f.entity}:${f.key}` === event.target.value);
                  if (chosen)
                    onChange({
                      ...rule,
                      counted_field: { entity: chosen.entity, key: chosen.key },
                    });
                }}
              >
                {counted === '' ? <option value="">Choose a field</option> : null}
                {fields.map((f) => (
                  <option key={`${f.entity}:${f.key}`} value={`${f.entity}:${f.key}`}>
                    {f.label}
                  </option>
                ))}
              </select>
            </SettingRow>
            <SettingRow
              label="Unit label"
              hint="Shown in headers and on cards, as a count and its unit."
            >
              <span className="inline-flex gap-1.5">
                <Input
                  className="w-[110px]"
                  aria-label="Unit, singular"
                  value={rule.unit_label}
                  onChange={(event) => {
                    onChange({ ...rule, unit_label: event.target.value });
                  }}
                />
                <Input
                  className="w-[110px]"
                  aria-label="Unit, plural"
                  value={rule.unit_label_plural}
                  onChange={(event) => {
                    onChange({ ...rule, unit_label_plural: event.target.value });
                  }}
                />
              </span>
            </SettingRow>
            <SettingRow
              label="One-time prices"
              hint="Off by default. A one-time price is shown beside the monthly value and never added to it."
            >
              <SegmentedControl
                label="One-time prices"
                value={rule.include_one_time === true ? 'on' : 'off'}
                options={[
                  { value: 'on', label: 'Offer' },
                  { value: 'off', label: 'Do not offer' },
                ]}
                onValueChange={(value) => {
                  onChange({ ...rule, include_one_time: value === 'on' });
                }}
              />
            </SettingRow>
          </>
        ) : null}
        <SettingRow
          label="Recurring value"
          hint="Every recurring price is shown per month, as Revenue counts MRR: a yearly price divides by 12, other intervals by their length."
        >
          <span className="font-mono">/mo</span>
        </SettingRow>
      </div>
    </Panel>
  );
}
