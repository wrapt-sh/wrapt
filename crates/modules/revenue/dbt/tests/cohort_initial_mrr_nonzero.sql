-- Cohort invariant: any non-trivial cohort (cohort_size >= 5) must have
-- initial_mrr > 0. Violations indicate the cohort membership SQL and the
-- customer_mrr_monthly snapshot have drifted out of alignment — the exact
-- class of bug that produced >100% retention.
--
-- The cohort_size >= 5 guard tolerates the rare edge case of small cohorts
-- composed entirely of same-calendar-month starters+churners (their
-- delta_in_month sums to 0). Remove the guard if you want stricter signal.
select
    source_id,
    cohort_month,
    cohort_size,
    initial_mrr
from {{ ref('cohort_matrix') }}
where period_offset = 0
  and cohort_size >= 5
  and initial_mrr <= 0
