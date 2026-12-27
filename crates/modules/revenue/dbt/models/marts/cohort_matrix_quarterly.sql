-- Cohort retention matrix, quarterly grain. cohort_month holds the first day
-- of each cohort's first-event quarter (column name kept for API compatibility
-- with cohort_matrix). period_offset is in QUARTERS. MRR snapshots are
-- reconstructed by quarterly running-sum of subscription_mrr_events.mrr_delta
-- per customer.
--
-- Revenue retention = retained_mrr / initial_mrr.
-- Logo retention   = retained_customers / cohort_size.

with cohorts as (
    select
        e.source_id                                 as source_id,
        e.customer_id                               as customer_id,
        toStartOfQuarter(min(e.event_ts))           as cohort_quarter
    from {{ ref('subscription_mrr_events') }} e
    inner join {{ ref('stg_stripe__customers') }} c
        on e.source_id = c.source_id and e.customer_id = c.customer_id
    group by e.source_id, e.customer_id
),

quarterly_deltas as (
    select
        source_id,
        customer_id,
        toStartOfQuarter(event_ts)                  as event_quarter,
        toInt64(sum(mrr_delta))                     as delta_in_quarter
    from {{ ref('subscription_mrr_events') }}
    group by source_id, customer_id, event_quarter
),

customer_quarters as (
    select
        c.source_id                                 as source_id,
        c.customer_id                               as customer_id,
        c.cohort_quarter                            as cohort_quarter,
        addQuarters(c.cohort_quarter, n)            as snapshot_quarter
    from cohorts c
    array join range(
        0,
        toUInt32(dateDiff('quarter', c.cohort_quarter, toStartOfQuarter(today())) + 1)
    ) as n
),

quarterly_mrr as (
    select
        cq.source_id                                as source_id,
        cq.customer_id                              as customer_id,
        cq.cohort_quarter                           as cohort_quarter,
        cq.snapshot_quarter                         as snapshot_quarter,
        toInt64(sum(coalesce(qd.delta_in_quarter, 0)) over (
            partition by cq.source_id, cq.customer_id
            order by cq.snapshot_quarter
            rows between unbounded preceding and current row
        ))                                          as mrr
    from customer_quarters cq
    left join quarterly_deltas qd
        on  qd.source_id = cq.source_id
       and  qd.customer_id = cq.customer_id
       and  qd.event_quarter = cq.snapshot_quarter
),

cohort_totals as (
    select
        source_id,
        cohort_quarter,
        countDistinct(customer_id)                          as cohort_size,
        toInt64(sum(if(snapshot_quarter = cohort_quarter, mrr, 0))) as initial_mrr
    from quarterly_mrr
    group by source_id, cohort_quarter
)

select
    qm.source_id                                    as source_id,
    qm.cohort_quarter                               as cohort_month,
    toUInt32(dateDiff('quarter', qm.cohort_quarter, qm.snapshot_quarter)) as period_offset,
    any(ct.cohort_size)                             as cohort_size,
    any(ct.initial_mrr)                             as initial_mrr,
    toUInt32(countIf(qm.mrr > 0))                   as retained_customers,
    toInt64(sum(qm.mrr))                            as retained_mrr,
    if(any(ct.initial_mrr) > 0,
       round(sum(qm.mrr) / any(ct.initial_mrr), 4),
       0.0)                                         as revenue_retention_pct,
    if(any(ct.cohort_size) > 0,
       round(countIf(qm.mrr > 0) / any(ct.cohort_size), 4),
       0.0)                                         as logo_retention_pct
from quarterly_mrr qm
inner join cohort_totals ct
    on qm.source_id = ct.source_id and qm.cohort_quarter = ct.cohort_quarter
group by qm.source_id, qm.cohort_quarter, qm.snapshot_quarter
order by qm.source_id, qm.cohort_quarter, period_offset
