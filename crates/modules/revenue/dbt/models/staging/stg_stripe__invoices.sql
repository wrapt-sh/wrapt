{{
    config(
        materialized='table',
        order_by='(source_id, invoice_id)'
    )
}}

select
    source_id,
    id as invoice_id,
    customer_id,
    subscription_id,
    status,
    total,
    JSONExtractUInt(payload, 'total_excluding_tax') as total_excluding_tax,
    -- Pre-discount amount for list-price MRR (ChartMogul-style). Fallback chain:
    --   1. subtotal_excluding_tax (Stripe API 2022-11-15+, pre-discount pre-tax)
    --   2. subtotal (legacy API, pre-invoice-discount, may include tax)
    --   3. total_excluding_tax (post-discount floor — never dips below this)
    -- The greatest() construction ensures the column never goes below
    -- the already-discounted value, which would break sign assumptions
    -- in subscription_mrr_events.
    greatest(
        JSONExtractUInt(payload, 'subtotal_excluding_tax'),
        JSONExtractUInt(payload, 'subtotal'),
        JSONExtractUInt(payload, 'total_excluding_tax')
    ) as subtotal_excluding_tax,
    amount_paid,
    amount_due,
    currency,
    created_ts,
    paid_at,
    JSONExtractString(payload, 'billing_reason') as billing_reason,
    toDateTime(JSONExtractUInt(payload, 'period_start')) as period_start,
    toDateTime(JSONExtractUInt(payload, 'period_end')) as period_end,
    -- Tax: prefer modern aggregated `total_taxes` (2022-11-15+); fall back to
    -- legacy `tax`. On this account's API version `total_taxes` is absent in
    -- most payloads, so `tax` is the load-bearing source.
    toInt64(coalesce(
        nullif(JSONExtractInt(payload, 'total_taxes'), 0),
        JSONExtractInt(payload, 'tax')
    )) as tax_amount,
    -- Discount: prefer modern `total_discount_amounts[*].amount` via
    -- higher-order function (avoids correlated arrayJoin which is unsupported
    -- in scalar context). Fallback for the ~3 historical invoices without the
    -- field is `greatest(subtotal - total - tax, 0)`, which equals the
    -- coupon discount when present.
    --
    -- Clamp: `total_discount_amounts[].amount` can report a coupon's face
    -- value (e.g. an absolute-amount coupon configured for a large multi-cycle
    -- value) that exceeds what the invoice actually discounted. The cash-
    -- relevant discount has a hard ceiling of `subtotal - total - tax` — you
    -- cannot effectively discount more than the gap between list and charged.
    -- Capping here prevents downstream cashflow from showing a discount
    -- larger than the invoice itself.
    least(
        toInt64(coalesce(
            nullif(
                arraySum(
                    x -> JSONExtractInt(x, 'amount'),
                    JSONExtractArrayRaw(payload, 'total_discount_amounts')
                ),
                0
            ),
            greatest(
                toInt64(JSONExtractUInt(payload, 'subtotal'))
                  - toInt64(total)
                  - toInt64(JSONExtractInt(payload, 'tax')),
                0
            )
        )),
        greatest(
            toInt64(JSONExtractUInt(payload, 'subtotal'))
              - toInt64(total)
              - toInt64(JSONExtractInt(payload, 'tax')),
            toInt64(0)
        )
    ) as discount_amount
from (
    select *
    from {{ stripe_source('stripe_invoices') }}
    order by _fetched_at desc
    limit 1 by source_id, id
)
where deleted = 0
