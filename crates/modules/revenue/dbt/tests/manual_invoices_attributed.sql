-- Fail if any paid `manual` invoice eligible for MRR attribution is not
-- attributed to a virtual subscription in subscription_mrr_events.
--
-- Attribution mapping: each eligible manual invoice should produce MRR
-- events under virtual_sub_id = 'manual:<customer_id>:<line_item_price_id>'.
-- If that virtual sub has 0 events, the invoice's revenue is silently
-- dropped.
--
-- Eligibility (matches stg_stripe__manual_mrr_items filter — Phase 5):
--   * non-empty customer + price_id
--   * non-zero subtotal
--   * period spans at least one day
--   * not a `unit_amount = 0 AND quantity > 1` custom-amount override
--     (Stripe's idiom for ad-hoc flat-fee lines like "Read-Only",
--     "a custom-priced plan", etc.)
with eligible_manual_invoices as (
    select
        i.source_id,
        i.id                                                    as invoice_id,
        JSONExtractString(i.payload, 'customer')                as customer_id,
        JSONExtractString(i.payload, 'lines', 'data', 1, 'price', 'id') as price_id,
        toUInt32(JSONExtractUInt(i.payload, 'lines', 'data', 1, 'quantity')) as quantity,
        toInt64(JSONExtractInt(i.payload, 'lines', 'data', 1, 'price', 'unit_amount')) as unit_amount,
        (JSONExtractUInt(i.payload, 'period_end')
         - JSONExtractUInt(i.payload, 'period_start')) as period_secs,
        'manual:'
            || JSONExtractString(i.payload, 'customer')
            || ':'
            || JSONExtractString(i.payload, 'lines', 'data', 1, 'price', 'id')
                                                                as expected_virtual_sub_id
    from {{ stripe_source('stripe_invoices') }} i
    where JSONExtractString(i.payload, 'billing_reason') = 'manual'
      and JSONExtractString(i.payload, 'status') = 'paid'
      and greatest(
              JSONExtractInt(i.payload, 'subtotal_excluding_tax'),
              JSONExtractInt(i.payload, 'subtotal'),
              JSONExtractInt(i.payload, 'total_excluding_tax')
          ) > 0
      and JSONExtractString(i.payload, 'lines', 'data', 1, 'price', 'id') != ''
      and JSONExtractString(i.payload, 'customer') != ''
),

manual_invoices_with_price as (
    select
        e.source_id,
        e.invoice_id,
        e.customer_id,
        e.price_id,
        e.expected_virtual_sub_id
    from eligible_manual_invoices e
    where
        -- Include signal: explicit coverage period.
        e.period_secs > 0
        -- Exclude custom-amount overrides.
        and not (e.unit_amount = 0 and e.quantity > 1)
),

attributed_virtual_subs as (
    select distinct source_id, subscription_id
    from {{ ref('subscription_mrr_events') }}
    where subscription_id like 'manual:%'
)

select
    m.source_id,
    m.invoice_id,
    m.customer_id,
    m.price_id,
    m.expected_virtual_sub_id
from manual_invoices_with_price m
left join attributed_virtual_subs a
    on m.source_id = a.source_id
   and m.expected_virtual_sub_id = a.subscription_id
where a.subscription_id is null
