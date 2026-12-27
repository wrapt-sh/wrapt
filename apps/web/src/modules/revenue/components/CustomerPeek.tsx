import { DrawerTitle, cn } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import type { ReactNode } from 'react';
import { type PeekComponentProps } from '@/shell/sdk';
import { customerQuery } from '../api';
import {
  billingLabel,
  dayLabel,
  moneyFull,
  moneyPrecise,
  moneySigned,
  moneyUnit,
  monthYearShort,
} from '../format';
import type { CustomerDetail, CustomerLink, PaymentRow } from '../types';
import { CompanyLink } from './LargestMovements';
import { MOVEMENT_LABEL } from './parts';

/** `stripe:<source>:<customer>` to its two parts, or undefined when it is not one. */
function parts(ref: string): { source: string; customer: string } | undefined {
  const match = /^stripe:([^:]+):(.+)$/.exec(ref);
  return match?.[1] && match[2] ? { source: match[1], customer: match[2] } : undefined;
}

const ACCOUNT_METHOD: Record<string, string> = {
  manual: 'set by hand',
  product_trait: 'by product trait',
  stripe_metadata: 'by Stripe metadata',
  checkout_reference: 'by checkout reference',
};
const COMPANY_METHOD: Record<string, string> = {
  manual: 'set by hand',
  account_company: 'from the product account',
  crm_resolver_domain: 'matched by email domain',
};

/** The mockup's `.dsec`: an eyebrow over the section's rows. */
function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <span className="text-[11px] font-medium tracking-[0.06em] text-fg-3 uppercase">{title}</span>
      {children}
    </section>
  );
}

/** The mockup's `.linkrow`: a bordered row. */
function Row({ children, className }: { children: ReactNode; className?: string }) {
  return (
    <div
      className={cn(
        'flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-[12.5px]',
        className,
      )}
    >
      {children}
    </div>
  );
}

function Evidence({ link }: { link: CustomerLink | null | undefined }) {
  if (!link) return <p className="text-xs text-fg-3">Not linked yet.</p>;
  const company = link.company_method ? COMPANY_METHOD[link.company_method] : undefined;
  const account = link.account_method ? ACCOUNT_METHOD[link.account_method] : undefined;
  return (
    <div className="flex flex-col gap-0.5 text-xs text-fg-3">
      {link.company ? <span>Company: {company ?? link.company_method ?? 'linked'}</span> : null}
      {link.account_ref ? (
        <span>
          Account: {link.account_ref}
          {account ? `, ${account}` : ''}
        </span>
      ) : null}
    </div>
  );
}

const money = (p: PaymentRow): string => moneyPrecise(p.amount_cents, p.currency);

function Body({ detail }: { detail: CustomerDetail }) {
  const { customer, link } = detail;
  const c = customer.currency;
  return (
    <div className="mt-3 flex flex-col gap-4">
      <Section title="Revenue">
        <Row>
          <span className="min-w-0 flex-1">
            <b className="font-semibold">{moneyFull(customer.mrr_cents, c)} MRR</b>
            {` · ${customer.plan ?? 'No plan'}, ${billingLabel(customer.billing_interval).toLowerCase()} · ${String(customer.seats)} seats · paying since ${customer.paying_since ? dayLabel(customer.paying_since) : '–'}`}
          </span>
        </Row>
      </Section>
      <Section title="Linked to">
        <Row>
          <CompanyLink customer={customer.customer} />
        </Row>
        <Evidence link={link} />
      </Section>
      <Section title="Movement history">
        {detail.movements.length === 0 ? (
          <p className="text-xs text-fg-3">No movements yet.</p>
        ) : (
          <ul className="flex flex-col gap-0.5 text-xs text-fg-3">
            {detail.movements.map((m) => (
              <li key={`${m.subscription_id}-${m.at}-${m.kind}`}>
                {`${dayLabel(m.at)}: ${MOVEMENT_LABEL[m.kind] ?? m.kind} ${moneySigned(m.mrr_delta_cents, c)}${m.detail ? ` (${m.detail})` : ''}`}
              </li>
            ))}
          </ul>
        )}
      </Section>
      <Section title="MRR by month">
        <ul className="flex flex-col gap-0.5 text-xs">
          {detail.mrr_history.map((p) => (
            <li key={p.period} className="flex justify-between gap-3">
              <span className="text-fg-3">{monthYearShort(p.period)}</span>
              <span className="tabular-nums">{moneyFull(p.mrr_cents, c)}</span>
            </li>
          ))}
        </ul>
      </Section>
      <Section title="Subscriptions">
        {detail.subscriptions.map((s) => (
          <Row key={s.subscription_id} className="flex-col items-stretch gap-1">
            <span className="text-fg-2">
              {s.status} · {moneyFull(s.mrr_cents, c)} MRR · {String(s.paid_seats)} paid,{' '}
              {String(s.free_seats)} free seats
            </span>
            {s.items.map((item) => (
              <span key={`${item.product}-${item.interval}-${item.kind}`}>
                {`${item.product} · ${String(item.quantity)} × ${moneyUnit(item.unit_amount_cents, c)} per ${item.interval}`}
              </span>
            ))}
          </Row>
        ))}
      </Section>
      <Section title="Payments">
        {detail.payments.length + detail.refunds.length === 0 ? (
          <p className="text-xs text-fg-3">No payments yet.</p>
        ) : (
          <ul className="flex flex-col gap-0.5 text-xs text-fg-3">
            {detail.payments.map((p) => (
              <li key={`pay-${p.at}`}>{`${dayLabel(p.at)}: ${p.description} ${money(p)}`}</li>
            ))}
            {detail.refunds.map((p) => (
              <li key={`ref-${p.at}`}>{`${dayLabel(p.at)}: Refund ${money(p)}`}</li>
            ))}
          </ul>
        )}
      </Section>
      <p className="text-xs text-fg-3">
        Stripe customer <span className="tabular-nums">{customer.customer.customer_id}</span>
      </p>
    </div>
  );
}

/**
 * The customer drawer (ADR-0026, D21): `?peek=stripe:<source>:<customer>`. It renders its own
 * title (the customer's name) and the mockup's company-drawer blocks (`.dsec`, `.linkrow`) for
 * revenue, link evidence, movement history, subscriptions and payments. The read enforces access:
 * `dc:revenue` missing or an unknown customer say so here.
 */
export default function CustomerPeek({ refId, titleProps }: PeekComponentProps) {
  const ids = parts(refId);
  const detail = useQuery({
    ...customerQuery(ids?.source ?? '', ids?.customer ?? ''),
    enabled: ids !== undefined,
  });
  const status =
    typeof detail.error === 'object' && detail.error !== null && 'status' in detail.error
      ? detail.error.status
      : undefined;
  const name = detail.data?.customer.customer.name;
  return (
    <>
      <DrawerTitle
        {...titleProps}
        className="text-[19px] leading-[1.3] font-semibold tracking-[-0.015em] outline-none"
      >
        {name ?? 'Customer'}
      </DrawerTitle>
      {detail.data ? (
        <Body detail={detail.data} />
      ) : ids === undefined || status === 404 ? (
        <p className="mt-3 text-md text-fg-2">Customer not found.</p>
      ) : status === 403 ? (
        <p className="mt-3 text-md text-fg-2">Revenue is hidden from your account.</p>
      ) : detail.isError ? (
        <p role="alert" className="mt-3 text-bad-ink">
          The customer could not be loaded.
        </p>
      ) : (
        <p role="status" className="mt-3 text-fg-3">
          Loading
        </p>
      )}
    </>
  );
}
