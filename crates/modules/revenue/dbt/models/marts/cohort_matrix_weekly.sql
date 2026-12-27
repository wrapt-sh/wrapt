-- Cohort retention matrix, weekly grain. cohort_month holds the Monday of each
-- cohort's first-event week (column name kept for API compatibility with
-- cohort_matrix; see apps/api/src/api/metrics/cohorts.py). period_offset is in
-- WEEKS. MRR snapshots are reconstructed by weekly running-sum of
-- subscription_mrr_events.mrr_delta per customer.
--
-- Revenue retention = retained_mrr / initial_mrr.
-- Logo retention   = retained_customers / cohort_size.

with cohorts as (
    -- A customer's cohort is the Monday of the week of their FIRST paid invoice
    -- (first MRR event). Zombie subs excluded via INNER JOIN to customers.
    select
        e.source_id                                 as source_id,
        e.customer_id                               as customer_id,
        toMonday(min(e.event_ts))                   as cohort_week
    from {{ ref('subscription_mrr_events') }} e
    inner join {{ ref('stg_stripe__customers') }} c
        on e.source_id = c.source_id and e.customer_id = c.customer_id
    group by e.source_id, e.customer_id
),

weekly_deltas as (
    select
        source_id,
        customer_id,
        toMonday(event_ts)                          as event_week,
        toInt64(sum(mrr_delta))                     as delta_in_week
    from {{ ref('subscription_mrr_events') }}
    group by source_id, customer_id, event_week
),

-- Spine of (customer, snapshot_week) from cohort_week through current Monday.
customer_weeks as (
    select
        c.source_id                                 as source_id,
        c.customer_id                               as customer_id,
        c.cohort_week                               as cohort_week,
        addWeeks(c.cohort_week, n)                  as snapshot_week
    from cohorts c
    array join range(
        0,
        toUInt32(dateDiff('week', c.cohort_week, toMonday(today())) + 1)
    ) as n
),

weekly_mrr as (
    select
        cw.source_id                                as source_id,
        cw.customer_id                              as customer_id,
        cw.cohort_week                              as cohort_week,
        cw.snapshot_week                            as snapshot_week,
        toInt64(sum(coalesce(wd.delta_in_week, 0)) over (
            partition by cw.source_id, cw.customer_id
            order by cw.snapshot_week
            rows between unbounded preceding and current row
        ))                                          as mrr
    from customer_weeks cw
    left join weekly_deltas wd
        on  wd.source_id = cw.source_id
       and  wd.customer_id = cw.customer_id
       and  wd.event_week = cw.snapshot_week
),

cohort_totals as (
    select
        source_id,
        cohort_week,
        countDistinct(customer_id)                          as cohort_size,
        toInt64(sum(if(snapshot_week = cohort_week, mrr, 0))) as initial_mrr
    from weekly_mrr
    group by source_id, cohort_week
)

select
    wm.source_id                                    as source_id,
    wm.cohort_week                                  as cohort_month,
    toUInt32(dateDiff('week', wm.cohort_week, wm.snapshot_week)) as period_offset,
    any(ct.cohort_size)                             as cohort_size,
    any(ct.initial_mrr)                             as initial_mrr,
    toUInt32(countIf(wm.mrr > 0))                   as retained_customers,
    toInt64(sum(wm.mrr))                            as retained_mrr,
    if(any(ct.initial_mrr) > 0,
       round(sum(wm.mrr) / any(ct.initial_mrr), 4),
       0.0)                                         as revenue_retention_pct,
    if(any(ct.cohort_size) > 0,
       round(countIf(wm.mrr > 0) / any(ct.cohort_size), 4),
       0.0)                                         as logo_retention_pct
from weekly_mrr wm
inner join cohort_totals ct
    on wm.source_id = ct.source_id and wm.cohort_week = ct.cohort_week
group by wm.source_id, wm.cohort_week, wm.snapshot_week
order by wm.source_id, wm.cohort_week, period_offset
