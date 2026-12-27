-- Cohort retention matrix, yearly grain. cohort_month holds the first day
-- of each cohort's first-event year (column name kept for API compatibility
-- with cohort_matrix). period_offset is in YEARS. MRR snapshots are
-- reconstructed by yearly running-sum of subscription_mrr_events.mrr_delta
-- per customer.
--
-- Revenue retention = retained_mrr / initial_mrr.
-- Logo retention   = retained_customers / cohort_size.

with cohorts as (
    select
        e.source_id                                 as source_id,
        e.customer_id                               as customer_id,
        toStartOfYear(min(e.event_ts))              as cohort_year
    from {{ ref('subscription_mrr_events') }} e
    inner join {{ ref('stg_stripe__customers') }} c
        on e.source_id = c.source_id and e.customer_id = c.customer_id
    group by e.source_id, e.customer_id
),

yearly_deltas as (
    select
        source_id,
        customer_id,
        toStartOfYear(event_ts)                     as event_year,
        toInt64(sum(mrr_delta))                     as delta_in_year
    from {{ ref('subscription_mrr_events') }}
    group by source_id, customer_id, event_year
),

customer_years as (
    select
        c.source_id                                 as source_id,
        c.customer_id                               as customer_id,
        c.cohort_year                               as cohort_year,
        addYears(c.cohort_year, n)                  as snapshot_year
    from cohorts c
    array join range(
        0,
        toUInt32(dateDiff('year', c.cohort_year, toStartOfYear(today())) + 1)
    ) as n
),

yearly_mrr as (
    select
        cy.source_id                                as source_id,
        cy.customer_id                              as customer_id,
        cy.cohort_year                              as cohort_year,
        cy.snapshot_year                            as snapshot_year,
        toInt64(sum(coalesce(yd.delta_in_year, 0)) over (
            partition by cy.source_id, cy.customer_id
            order by cy.snapshot_year
            rows between unbounded preceding and current row
        ))                                          as mrr
    from customer_years cy
    left join yearly_deltas yd
        on  yd.source_id = cy.source_id
       and  yd.customer_id = cy.customer_id
       and  yd.event_year = cy.snapshot_year
),

cohort_totals as (
    select
        source_id,
        cohort_year,
        countDistinct(customer_id)                          as cohort_size,
        toInt64(sum(if(snapshot_year = cohort_year, mrr, 0))) as initial_mrr
    from yearly_mrr
    group by source_id, cohort_year
)

select
    ym.source_id                                    as source_id,
    ym.cohort_year                                  as cohort_month,
    toUInt32(dateDiff('year', ym.cohort_year, ym.snapshot_year)) as period_offset,
    any(ct.cohort_size)                             as cohort_size,
    any(ct.initial_mrr)                             as initial_mrr,
    toUInt32(countIf(ym.mrr > 0))                   as retained_customers,
    toInt64(sum(ym.mrr))                            as retained_mrr,
    if(any(ct.initial_mrr) > 0,
       round(sum(ym.mrr) / any(ct.initial_mrr), 4),
       0.0)                                         as revenue_retention_pct,
    if(any(ct.cohort_size) > 0,
       round(countIf(ym.mrr > 0) / any(ct.cohort_size), 4),
       0.0)                                         as logo_retention_pct
from yearly_mrr ym
inner join cohort_totals ct
    on ym.source_id = ct.source_id and ym.cohort_year = ct.cohort_year
group by ym.source_id, ym.cohort_year, ym.snapshot_year
order by ym.source_id, ym.cohort_year, period_offset
