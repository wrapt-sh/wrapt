-- Invariant: per-tenant, >= 98% of paid subscription_cycle/create invoice
-- lines have a recognized recurring interval extracted from price.recurring.interval.
-- A few lines may lack price.id; more than that is an extraction failure.
--
-- Note: line_unit_amount = 0 is intentionally NOT treated as missing because
-- Stripe volume/tiered prices legitimately report unit_amount = 0 at the price
-- level while the actual charge appears in line.amount. Only a NULL unit_amount
-- (JSON extraction failure) combined with a missing interval indicates a bad row.
--
-- Test is tenant-agnostic: it computes missing-rate per tenant and
-- fails if ANY tenant exceeds 2% missing. Returns offending tenant rows.
with stats as (
    select
        source_id,
        countIf(
            line_recurring_interval not in ('day', 'week', 'month', 'year')
        ) as missing,
        count(*) as total
    from {{ ref('stg_stripe__invoice_lines') }}
    where invoice_status = 'paid'
      and billing_reason in ('subscription_cycle', 'subscription_create')
    group by source_id
)
select source_id, missing, total,
       round(100.0 * missing / total, 2) as missing_pct
from stats
where total > 100  -- only enforce on tenants with meaningful volume
  and missing > total * 0.02
