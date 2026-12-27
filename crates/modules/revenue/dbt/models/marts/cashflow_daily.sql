{{ config(materialized='table', order_by='(source_id, date)') }}

-- Daily cash flow — ChartMogul-style breakdown at charge-event basis.
-- Distinct from MRR (recognized revenue, not cash). Each row aggregates all
-- currencies for a tenant/date; the API layer re-aggregates across currencies
-- because FX normalization is a documented non-goal.
--
-- Columns:
--   gross_subscription_cash — cash from charges whose invoice had a subscription_id
--   non_recurring_cash      — cash from one-off charges (no invoice, or invoice without subscription)
--   discounts               — invoice discount, allocated proportionally to each charge's share
--   taxes                   — invoice tax, allocated proportionally to each charge's share
--   transaction_fees        — sum of balance_transaction.fee for charge/refund/application/Stripe fee types
--   balance                 — signed sum of balance_transaction.amount for type='adjustment'
--                             (chargebacks, dispute reserves, manual corrections). NOT payouts/transfers.
--   gross_cash_flow         — gross_subscription + non_recurring + balance
--   refunds                 — sum of refund.amount (source of truth = stripe_refunds, NOT charge.amount_refunded)
--   net_cash_flow           — gross_cash_flow − discounts − taxes − fees − refunds
--
-- Legacy aliases (dropped in PR 2, kept here so the existing /metrics/cashflow
-- endpoint and dashboard card compile unchanged during PR 1):
--   gross_cash_in           — gross_subscription + non_recurring (= old sum(charge.amount) semantics)
--   net_cash                — gross_cash_in − refunds (old ChartMogul-style Net)

with
-- ── Cash inflows: every successful charge is a real money-in event.
-- LEFT JOIN to invoices for subscription-vs-non-recurring classification and
-- for invoice-level discount/tax allocation.
charges_with_invoice as (
    select
        c.source_id,
        toDate(c.created_ts)                           as date,
        c.currency,
        c.amount,
        coalesce(i.subscription_id, '')                as subscription_id,
        coalesce(i.discount_amount, toInt64(0))        as inv_discount,
        coalesce(i.tax_amount, toInt64(0))             as inv_tax,
        coalesce(i.total, toInt64(0))                  as inv_total
    from {{ ref('stg_stripe__charges') }} c
    left join {{ ref('stg_stripe__invoices') }} i
      on i.source_id = c.source_id and i.invoice_id = c.invoice_id
    where c.status = 'succeeded'
),

-- ── Per-charge facts. Discount/tax allocated proportionally to this charge's
-- share of invoice total. Common case (one charge per invoice) collapses to
-- 100%. Rounding bounded to ±1 cent per invoice.
charge_facts as (
    select
        source_id, date, currency,
        if(subscription_id != '', amount, toInt64(0))                            as gross_subscription_cash,
        if(subscription_id == '', amount, toInt64(0))                            as non_recurring_cash,
        if(inv_total > 0, toInt64(round(inv_discount * amount / inv_total)), toInt64(0))  as discounts,
        if(inv_total > 0, toInt64(round(inv_tax      * amount / inv_total)), toInt64(0))  as taxes,
        toInt64(0)                                                               as transaction_fees,
        toInt64(0)                                                               as balance,
        toInt64(0)                                                               as refunds
    from charges_with_invoice
),

-- ── Refunds: source of truth = stripe_refunds. Do NOT read charges.amount_refunded
-- (would double-count).
refund_facts as (
    select
        source_id,
        toDate(created_ts) as date,
        currency,
        toInt64(0) as gross_subscription_cash,
        toInt64(0) as non_recurring_cash,
        toInt64(0) as discounts,
        toInt64(0) as taxes,
        toInt64(0) as transaction_fees,
        toInt64(0) as balance,
        toInt64(amount) as refunds
    from {{ ref('stg_stripe__refunds') }}
    where status = 'succeeded'
),

-- ── Balance transactions: fees + balance adjustments.
-- Fees: type in (charge, refund, application_fee, stripe_fee).
-- Balance: type = adjustment (chargebacks, dispute reserves, manual corrections).
-- Payout / transfer intentionally excluded — those move money from Stripe to
-- bank, not new cash inflow; including them would double-count charges.
bt_facts as (
    select
        source_id,
        toDate(created_ts) as date,
        currency,
        toInt64(0) as gross_subscription_cash,
        toInt64(0) as non_recurring_cash,
        toInt64(0) as discounts,
        toInt64(0) as taxes,
        if(type in ('charge', 'refund', 'application_fee', 'stripe_fee'), toInt64(fee), toInt64(0))
            as transaction_fees,
        if(type = 'adjustment', toInt64(amount), toInt64(0))
            as balance,
        toInt64(0) as refunds
    from {{ ref('stg_stripe__balance_transactions') }}
)

-- Aggregate first; derive gross/net in the outer select to avoid
-- ClickHouse's ILLEGAL_AGGREGATION (aliased aggregates can't be referenced
-- inside other aggregates in the same SELECT list).
select
    source_id,
    date,
    currency,
    gross_subscription_cash,
    non_recurring_cash,
    discounts,
    taxes,
    transaction_fees,
    balance,
    -- Gross Cash Flow = subscription + non-recurring + balance.
    gross_subscription_cash + non_recurring_cash + balance                              as gross_cash_flow,
    refunds,
    -- Net Cash Flow (product decision; deviates from ChartMogul's "Net = Gross − Refunds"):
    -- Gross − Discounts − Taxes − Fees − Refunds.
    gross_subscription_cash + non_recurring_cash + balance
      - discounts - taxes - transaction_fees - refunds                                  as net_cash_flow,
    -- Legacy aliases (dropped in PR 2 — keep endpoint + dashboard compiling).
    gross_subscription_cash + non_recurring_cash                                        as gross_cash_in,
    gross_subscription_cash + non_recurring_cash - refunds                              as net_cash
from (
    select
        source_id,
        date,
        currency,
        sum(gross_subscription_cash) as gross_subscription_cash,
        sum(non_recurring_cash)      as non_recurring_cash,
        sum(discounts)               as discounts,
        sum(taxes)                   as taxes,
        sum(transaction_fees)        as transaction_fees,
        sum(balance)                 as balance,
        sum(refunds)                 as refunds
    from (
        select * from charge_facts
        union all
        select * from refund_facts
        union all
        select * from bt_facts
    )
    group by source_id, date, currency
)
order by source_id, date
