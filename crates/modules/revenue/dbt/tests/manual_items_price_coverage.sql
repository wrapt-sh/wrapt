{{ config(severity='warn') }}
-- Warn if > 2% of recent (last 90 days) manual MRR items have a
-- price_id that's missing from stg_stripe__prices. Missing prices force
-- the staging model into its 'unknown' interval bucket, which is less
-- accurate than the known-recurring computation. Phase 1c self-healing
-- (services/worker/src/worker/stripe_resource_fetch.py) should fetch
-- these on ingest; this test is the durable guardrail that catches
-- backfill races and deleted prices.
--
-- Severity is warn (not fail) because there's a baseline of pre-self-healing
-- races and deleted Stripe prices that can't be fixed retroactively. The
-- warning surfaces coverage drift so it can be investigated, not a hard
-- block.
with recent_items as (
    select source_id, price_id
    from {{ ref('stg_stripe__manual_mrr_items') }}
    where event_ts >= addDays(today(), -90)
),

coverage as (
    select
        m.source_id,
        countIf(p.price_id = '')                     as missing,
        count()                                      as total,
        countIf(p.price_id = '') * 1.0 / count()     as missing_ratio
    from recent_items m
    left join {{ ref('stg_stripe__prices') }} p
        on m.source_id = p.source_id and m.price_id = p.price_id
    group by m.source_id
)

select source_id, missing, total, missing_ratio
from coverage
where missing_ratio > 0.02
  and total > 10  -- don't flag tenants with insufficient sample size
