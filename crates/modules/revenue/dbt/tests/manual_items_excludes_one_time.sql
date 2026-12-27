-- Fail if stg_stripe__manual_mrr_items contains a row whose price is a
-- pure `one_time` line with no coverage period — those are revenue, not
-- reliable MRR evidence, and shouldn't synthesize virtual subs.
--
-- The manual staging model's include rule is:
--   period_days > 0 AND not (unit_amount=0 AND qty>1)
-- This test verifies the rule holds against the raw payload. A row
-- here means the filter missed a case (e.g. a schema shift moved the
-- `period.*` fields) and the customer will get a spurious churn event.
with raw_flags as (
    select
        m.source_id,
        m.invoice_id,
        m.virtual_sub_id,
        dateDiff('day', m.period_start, m.period_end) as period_days,
        count() over (
            partition by m.source_id, m.customer_id, m.price_id
        ) as chain_count,
        JSONExtractUInt(
            anyLast(i.payload), 'lines', 'data', 1, 'quantity'
        ) as quantity,
        JSONExtractInt(
            anyLast(i.payload), 'lines', 'data', 1, 'price', 'unit_amount'
        ) as unit_amount
    from {{ ref('stg_stripe__manual_mrr_items') }} m
    inner join {{ stripe_source('stripe_invoices') }} i
        on m.source_id = i.source_id and m.invoice_id = i.id
    group by m.source_id, m.invoice_id, m.virtual_sub_id,
             m.period_start, m.period_end, m.customer_id, m.price_id
)

select source_id, invoice_id, virtual_sub_id, period_days, chain_count,
       quantity, unit_amount
from raw_flags
where period_days <= 0
   or (unit_amount = 0 and quantity > 1)
