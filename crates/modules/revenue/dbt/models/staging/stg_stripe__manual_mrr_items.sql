{{
    config(
        materialized='table',
        engine='MergeTree()',
        order_by='(source_id, virtual_sub_id, event_ts)'
    )
}}

-- Per-paid-manual-invoice staging row used to synthesize virtual
-- subscriptions for manual (enterprise / one-off) recurring billings.
--
-- INCLUDE SIGNAL: `period_days > 0`. Manual-billed enterprise
-- subscriptions often carry `price.type = 'one_time'`, so price type is
-- not enough to distinguish MRR from one-off services. A coverage period
-- is the durable MRR signal. Repeated zero-period invoices are not enough:
-- duplicate operational invoices can otherwise synthesize fake MRR and
-- fake churn.
--
-- DIVISOR: For invoices whose price lacks `recurring.interval`
-- (Stripe manual billing commonly uses one_time prices for a year's
-- coverage), use the same formula as dbt/macros/invoice_monthly_mrr.sql:
--     monthly_mrr = subtotal / greatest(round(days / 30.44), 1)
-- Never bucket a 45-200 day period as one month: a 70-day $7,000 invoice
-- is $3,500/mo, not $7,000/mo.
--
-- Virtual sub id convention: `manual:<customer_id>:<price_id>`
--   — same customer + same price across time = one virtual sub, so an
--     annual renewal 13 months later extends the same sub rather than
--     creating a spurious churn + reactivation.

with raw_manual as (
    select
        source_id,
        id as invoice_id,
        JSONExtractString(payload, 'customer') as customer_id,
        JSONExtractString(payload, 'lines', 'data', 1, 'price', 'id') as line_price_id,
        JSONExtractString(payload, 'lines', 'data', 1, 'price', 'type') as line_price_type,
        JSONExtractString(payload, 'lines', 'data', 1, 'price', 'recurring', 'interval') as line_interval,
        toUInt32(JSONExtractUInt(payload, 'lines', 'data', 1, 'price', 'recurring', 'interval_count')) as line_interval_count,
        toInt64(JSONExtractInt(payload, 'lines', 'data', 1, 'price', 'unit_amount')) as line_unit_amount,
        toUInt32(JSONExtractUInt(payload, 'lines', 'data', 1, 'quantity')) as quantity,
        -- Amount dispatches on var('mrr_amount_source') so manual MRR
        -- uses the same source as cycle/create MRR (net-of-discount by
        -- default, matches ChartMogul). Fall back to `subtotal` when the
        -- selected field is 0 (some old payloads omit one of the two).
        --
        -- Fallback chain when selected field is 0. For manual invoices, `subtotal` is
        -- the pre-discount amount (post-JSON-extract raw field) and diverges from
        -- `total` when coupon discounts apply. We use `subtotal` here — not `total` as
        -- in the recurring macro — because manual invoices are one-off enterprise
        -- billings where the pre-discount amount is the intended MRR contribution.
        -- Both `net_price` and the default `subtotal_excluding_tax` modes share this
        -- `else` path; only `total_excluding_tax` mode is handled separately.
        {% if var('mrr_amount_source') == 'subtotal_excluding_tax' %}
        greatest(
            JSONExtractInt(payload, 'subtotal_excluding_tax'),
            JSONExtractInt(payload, 'subtotal')
        ) as subtotal_cents,
        {% elif var('mrr_amount_source') == 'plan_rate' %}
        -- Plan-rate mode for manual invoices: use invoice net amount,
        -- normalized by coverage period. Manual invoices commonly use
        -- ad-hoc one-time prices where unit_amount × quantity is not the
        -- recurring state ChartMogul uses; the invoice amount is the
        -- economic signal.
        greatest(
            JSONExtractInt(payload, 'total_excluding_tax'),
            JSONExtractInt(payload, 'total'),
            toInt64(0)
        ) as subtotal_cents,
        {% else %}
        greatest(
            JSONExtractInt(payload, 'total_excluding_tax'),
            JSONExtractInt(payload, 'subtotal')
        ) as subtotal_cents,
        {% endif %}
        toDateTime(JSONExtractUInt(payload, 'period_start')) as period_start,
        toDateTime(JSONExtractUInt(payload, 'period_end')) as period_end,
        -- Align MRR recognition with coverage period, not payment date.
        -- Manual enterprise invoices are often paid late (sometimes after
        -- period_end). `period_start` is the date the customer's MRR
        -- actually begins — matches how ChartMogul attributes manual
        -- billings. Clamp to `created` as a floor so we never emit an
        -- event with event_ts earlier than the invoice itself existed.
        greatest(
            toDateTime(JSONExtractUInt(payload, 'period_start')),
            toDateTime(JSONExtractUInt(payload, 'created'))
        ) as event_ts,
        JSONExtractString(payload, 'billing_reason') as billing_reason,
        JSONExtractString(payload, 'status') as status
    from {{ stripe_source('stripe_invoices') }}
    where JSONExtractString(payload, 'billing_reason') = 'manual'
      and JSONExtractString(payload, 'status') = 'paid'
      -- Tombstones (plan DT7c D7): an invoice whose latest row is a tombstone is dropped, whatever
      -- its earlier versions said. A tombstone payload carries no billing_reason, so the filters
      -- above would not see it.
      and (source_id, id) not in (
          select source_id, id
          from (
              select source_id, id, deleted
              from {{ stripe_source('stripe_invoices') }}
              order by _fetched_at desc
              limit 1 by source_id, id
          )
          where deleted = 1
      )
    order by _fetched_at desc
    limit 1 by source_id, id
),

-- Enrich each invoice with chain metadata for diagnostics only. The MRR
-- include rule below requires explicit coverage; chain repetition alone
-- is too weak and creates fake MRR for duplicate zero-period invoices.
raw_manual_with_chain as (
    select
        *,
        count() over (partition by source_id, customer_id, line_price_id)
            as chain_count,
        toFloat64(
            dateDiff('day',
                min(event_ts) over (partition by source_id, customer_id, line_price_id),
                max(event_ts) over (partition by source_id, customer_id, line_price_id))
        ) as chain_span_days
    from raw_manual
    where customer_id != '' and subtotal_cents > 0
),

with_price_fallback as (
    select
        r.source_id,
        r.invoice_id,
        r.customer_id,
        r.line_price_id,
        -- Prefer line item's embedded interval (most authoritative since it
        -- reflects the price at invoice time); fall back to staging prices.
        coalesce(nullIf(r.line_interval, ''), p.recurring_interval)       as interval_raw,
        if(r.line_interval_count > 0, r.line_interval_count,
           coalesce(p.recurring_interval_count, toUInt32(1)))              as interval_count,
        r.quantity,
        r.subtotal_cents,
        r.period_start,
        r.period_end,
        r.event_ts,
        coalesce(nullIf(r.line_price_type, ''), p.price_type)              as price_type_final,
        r.chain_count                                                      as chain_count,
        -- For chains with >=2 invoices, avg gap = span / (count-1).
        -- Otherwise 0 (won't be consulted; single invoices must have
        -- period_days > 0 to pass the filter).
        if(r.chain_count >= 2,
           greatest(r.chain_span_days / toFloat64(r.chain_count - 1), 1.0),
           0.0
        )                                                                  as chain_avg_gap_days
    from raw_manual_with_chain r
    left join {{ ref('stg_stripe__prices') }} p
        on r.source_id = p.source_id and r.line_price_id = p.price_id
    where r.customer_id != ''
      and r.subtotal_cents > 0
      -- Include signal: explicit coverage period. Zero-period manual
      -- invoices are revenue, but not reliable MRR evidence.
      and dateDiff('day', r.period_start, r.period_end) > 0
      -- Exclude custom-amount overrides: `unit_amount = 0` combined with
      -- a large `quantity` is Stripe's idiom for pricing ad-hoc flat fees
      -- ("Read-Only", "a custom-priced plan", etc.). ChartMogul
      -- does not treat these as MRR. A legitimate flat-rate subscription
      -- has unit_amount > 0 (the amount per unit) and quantity = 1.
      and not (r.line_unit_amount = 0 and r.quantity > 1)
),

with_monthly_mrr as (
    select
        source_id,
        invoice_id,
        customer_id,
        line_price_id                                                       as price_id,
        'manual:' || customer_id || ':' || line_price_id                    as virtual_sub_id,
        -- Classify the interval for downstream consumers (grace-period
        -- logic, display). 'unknown' when we couldn't resolve a recurring
        -- interval from either the invoice line or stg_stripe__prices.
        multiIf(
            interval_raw = 'month', 'month',
            interval_raw = 'year',  'year',
            interval_raw = 'week',  'week',
            interval_raw = 'day',   'day',
            'unknown'
        )                                                                   as inferred_interval,
        interval_count                                                      as inferred_interval_count,
        quantity,
        subtotal_cents,
        period_start,
        period_end,
        event_ts,
        -- Normalize to monthly MRR.
        -- Known recurring intervals: use the canonical interval arithmetic.
        -- Unknown + period_days > 0: subtotal / greatest(round(days/30.44), 1)
        -- Unknown + period_days = 0: filtered out upstream.
        toInt64(round(
            if(interval_raw = 'month',
                toFloat64(subtotal_cents) / greatest(interval_count, toUInt32(1)),
            if(interval_raw = 'year',
                toFloat64(subtotal_cents) / (12.0 * greatest(interval_count, toUInt32(1))),
            if(interval_raw = 'week',
                toFloat64(subtotal_cents) * (52.0 / 12.0) / greatest(interval_count, toUInt32(1)),
            if(interval_raw = 'day',
                toFloat64(subtotal_cents) * (365.0 / 12.0) / greatest(interval_count, toUInt32(1)),
            if(dateDiff('day', period_start, period_end) > 0,
                toFloat64(subtotal_cents)
                / greatest(round(dateDiff('day', period_start, period_end) / 30.44), 1),
                toFloat64(subtotal_cents)
                / greatest(round(toFloat64(chain_avg_gap_days) / 30.44), 1)
            )))))
        ))                                                                  as monthly_mrr_cents
    from with_price_fallback
)

select
    source_id,
    virtual_sub_id,
    customer_id,
    price_id,
    invoice_id,
    event_ts,
    period_start,
    period_end,
    quantity,
    subtotal_cents,
    inferred_interval,
    inferred_interval_count,
    monthly_mrr_cents
from with_monthly_mrr
