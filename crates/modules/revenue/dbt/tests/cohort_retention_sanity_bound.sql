-- Cohort sanity bound: revenue retention above 600% on a statistically-
-- meaningful cohort is almost certainly a data bug (divide-by-near-zero,
-- duplicate MRR events, or an aggregation error). Real cohorts can
-- legitimately reach 400-500% NDR when a few members scale into enterprise
-- accounts over several years; the 6x threshold is the bug-detection line.
--
-- Cohort size >= 20 filter: tiny cohorts can legitimately show multi-x
-- retention when one customer grows from a small initial_mrr into an
-- enterprise account. That's real expansion, not a data bug. The test
-- targets aggregation-level issues, so we restrict to cohorts whose
-- denominator is statistically stable.
select
    source_id,
    cohort_month,
    period_offset,
    cohort_size,
    initial_mrr,
    retained_mrr,
    revenue_retention_pct
from {{ ref('cohort_matrix') }}
where revenue_retention_pct > 6.0
  and cohort_size >= 20
