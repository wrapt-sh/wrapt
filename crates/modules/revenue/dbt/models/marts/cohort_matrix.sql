-- Cohort retention matrix: one row per (source_id, cohort_month, period_offset).
-- Revenue retention = retained_mrr / initial_mrr (standard NDR, can exceed 100%
-- for net-expansion cohorts).
-- Logo retention   = retained_customers / cohort_size.
--
-- Initial MRR is the per-customer MRR at their cohort month (the month they
-- first subscribed). Retained MRR at offset N is the same customers' MRR at
-- (cohort_month + N). Churned customers contribute 0 at later offsets.

with cohorts as (
    -- A customer's cohort is the month of their FIRST paid invoice (first MRR event).
    -- This aligns with customer_mrr_monthly.first_month and matches the
    -- ChartMogul/Baremetrics convention. Trial-only customers who never paid are
    -- naturally excluded. Zombie subs (subscriptions whose customer was deleted
    -- from Stripe) are excluded by INNER JOIN to stg_stripe__customers so they
    -- don't appear in cohort_size or in the UI drill-down.
    select
        e.source_id                                 as source_id,
        e.customer_id                               as customer_id,
        toStartOfMonth(min(e.event_ts))             as cohort_month
    from {{ ref('subscription_mrr_events') }} e
    inner join {{ ref('stg_stripe__customers') }} c
        on e.source_id = c.source_id and e.customer_id = c.customer_id
    group by e.source_id, e.customer_id
),

cohort_totals as (
    select
        c.source_id                                 as source_id,
        c.cohort_month                              as cohort_month,
        count(*)                                    as cohort_size,
        toInt64(sum(coalesce(h.mrr, 0)))            as initial_mrr
    from cohorts c
    left join {{ ref('customer_mrr_monthly') }} h
        on  h.source_id = c.source_id
       and  h.customer_id = c.customer_id
       and  h.snapshot_month = c.cohort_month
    group by c.source_id, c.cohort_month
),

spine as (
    select source_id, cohort_month, n as period_offset
    from (
        select
            source_id,
            cohort_month,
            toUInt32(dateDiff('month', cohort_month, toStartOfMonth(today()))) as max_off
        from cohort_totals
    )
    array join range(0, max_off + 1) as n
)

select
    sp.source_id                                    as source_id,
    sp.cohort_month                                 as cohort_month,
    sp.period_offset                                as period_offset,
    any(ct.cohort_size)                             as cohort_size,
    any(ct.initial_mrr)                             as initial_mrr,
    toUInt32(countIf(coalesce(h.mrr, 0) > 0))       as retained_customers,
    toInt64(sum(coalesce(h.mrr, 0)))                as retained_mrr,
    if(any(ct.initial_mrr) > 0,
       round(sum(coalesce(h.mrr, 0)) / any(ct.initial_mrr), 4),
       0.0)                                         as revenue_retention_pct,
    if(any(ct.cohort_size) > 0,
       round(countIf(coalesce(h.mrr, 0) > 0) / any(ct.cohort_size), 4),
       0.0)                                         as logo_retention_pct
from spine sp
inner join cohort_totals ct
    on sp.source_id = ct.source_id and sp.cohort_month = ct.cohort_month
inner join cohorts c
    on sp.source_id = c.source_id and sp.cohort_month = c.cohort_month
left join {{ ref('customer_mrr_monthly') }} h
    on  h.source_id = c.source_id
   and  h.customer_id = c.customer_id
   and  h.snapshot_month = addMonths(sp.cohort_month, sp.period_offset)
group by sp.source_id, sp.cohort_month, sp.period_offset
order by sp.source_id, sp.cohort_month, sp.period_offset
