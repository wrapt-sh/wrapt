{{
    config(
        order_by='(source_id, invoice_id)'
    )
}}

-- Per-invoice plan-rate aggregation: sum of per-item monthly MRR from
-- stg_stripe__invoice_item_states. Invoices where all selected lines
-- resolve to unit_amount = 0 (Stripe tiered/volume pricing) produce
-- plan_rate_cents = 0 and trigger the net_price fallback in the
-- invoice_plan_rate_mrr macro.
--
-- Final-state selection lives in stg_stripe__invoice_item_states (Phase
-- 5A, 2026-04-24). This model exists to preserve the plan_rate_cents
-- contract for consumers (subscription_mrr_events.recurring_invoices and
-- customer_activity) that don't need per-item granularity.

select
    source_id,
    invoice_id,
    toInt64(sum(item_monthly_mrr_cents)) as plan_rate_cents
from {{ ref('stg_stripe__invoice_item_states') }}
group by source_id, invoice_id
