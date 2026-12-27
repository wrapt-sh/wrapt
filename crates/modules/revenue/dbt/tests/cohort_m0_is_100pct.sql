-- Cohort invariant: at period_offset = 0, revenue_retention_pct must equal 1.0
-- (initial_mrr by definition equals retained_mrr for the same set of customers
-- in the same month). Tolerance: ±1% for rounding.
select
    source_id,
    cohort_month,
    initial_mrr,
    retained_mrr,
    revenue_retention_pct
from {{ ref('cohort_matrix') }}
where period_offset = 0
  and initial_mrr > 0
  and abs(revenue_retention_pct - 1.0) > 0.01
