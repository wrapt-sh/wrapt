-- Cohort invariant: cohort_matrix.cohort_size must equal the count of
-- distinct customers (not zombies) whose first MRR event is in cohort_month.
-- This is the same predicate the API drill-down uses, so matrix and
-- drill-down always agree on membership.
with first_paid as (
    select
        e.source_id                             as source_id,
        e.customer_id                           as customer_id,
        toStartOfMonth(min(e.event_ts))         as cohort_month
    from {{ ref('subscription_mrr_events') }} e
    inner join {{ ref('stg_stripe__customers') }} c
        on e.source_id = c.source_id and e.customer_id = c.customer_id
    group by e.source_id, e.customer_id
),
expected as (
    select source_id, cohort_month, count(*) as expected_size
    from first_paid
    group by source_id, cohort_month
),
actual as (
    select source_id, cohort_month, any(cohort_size) as actual_size
    from {{ ref('cohort_matrix') }}
    where period_offset = 0
    group by source_id, cohort_month
)
select
    coalesce(a.source_id, e.source_id)       as source_id,
    coalesce(a.cohort_month, e.cohort_month) as cohort_month,
    coalesce(a.actual_size, 0)               as actual_size,
    coalesce(e.expected_size, 0)             as expected_size
from actual a
full outer join expected e
    on a.source_id = e.source_id and a.cohort_month = e.cohort_month
where coalesce(a.actual_size, 0) != coalesce(e.expected_size, 0)
