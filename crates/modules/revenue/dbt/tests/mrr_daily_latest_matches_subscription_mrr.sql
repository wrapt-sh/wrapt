-- The latest date's MRR in mrr_daily must be close to sum(subscription_mrr.mrr)
-- for the same (tenant, currency). Tolerance: greatest(500 cents, 2% of
-- snapshot MRR). The 500¢ floor absorbs per-sub rounding; the 2% allowance
-- covers the structural gap between the two universes:
--   - subscription_mrr filters to status IN ('active','trialing','past_due').
--   - mrr_daily counts any sub whose running-sum is > 0 on the latest date,
--     including canceled subs whose last pre-cancel invoice had
--     monthly_mrr=0 (subscription_mrr_events.ends requires monthly_mrr>0
--     to emit a churn, so the sub's running sum never drains). Fixing that
--     upstream is a non-goal of this plan.
with daily_latest as (
    select source_id, currency, date, mrr
    from {{ ref('mrr_daily') }}
    where (source_id, date) in (
        select source_id, max(date)
        from {{ ref('mrr_daily') }}
        group by source_id
    )
),
snapshot as (
    select source_id, currency, toInt64(sum(mrr)) as mrr_snap
    from {{ ref('subscription_mrr') }}
    -- subscription_mrr holds the active subscriptions and those held by an override in force
    -- (canceled in Stripe, still carrying the override MRR in mrr_daily), so no status filter.
    group by source_id, currency
),
joined as (
    select
        coalesce(d.source_id, s.source_id)   as source_id,
        coalesce(d.currency, s.currency)     as currency,
        coalesce(d.mrr, 0)                   as daily_mrr,
        coalesce(s.mrr_snap, 0)              as snap_mrr
    from daily_latest d
    full outer join snapshot s
        on d.source_id = s.source_id and d.currency = s.currency
)
select *
from joined
where abs(daily_mrr - snap_mrr) > greatest(500, toInt64(snap_mrr * 0.02))
