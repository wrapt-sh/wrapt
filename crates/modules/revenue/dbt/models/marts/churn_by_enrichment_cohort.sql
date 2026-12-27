{{
    config(
        order_by='(source_id, cohort_month, dimension, value)'
    )
}}

-- Monthly churn broken out by firmographic cohort.
--
-- A customer "churned in month M" if they were active at the start of M
-- and inactive at the end of M. Active means MRR > 0 in the monthly
-- snapshot. Source: customer_mrr_monthly (Phase 4 mart) joined to
-- enriched_customer_snapshot for the firmographic dimensions.
--
-- Emits one row per (tenant, month, dimension, value) tuple where
-- dimension ∈ {'industry','employee_range','hq_country'} so the UI
-- heatmap can filter by dimension and compare values side by side.

with mrr_monthly as (
    select source_id, customer_id, snapshot_month, mrr
    from {{ ref('customer_mrr_monthly') }}
),

monthly_with_firm as (
    select
        m.source_id,
        m.customer_id,
        m.snapshot_month,
        m.mrr,
        e.industry,
        e.employee_range,
        e.hq_country
    from mrr_monthly m
    left join {{ ref('enriched_customer_snapshot') }} e
        on m.source_id = e.source_id and m.customer_id = e.customer_id
),

-- Active flag, plus the same flag for next month to detect churn
with_churn_flag as (
    select
        source_id,
        customer_id,
        snapshot_month,
        industry,
        employee_range,
        hq_country,
        (mrr > 0) as is_active,
        leadInFrame(mrr > 0, 1, false) over (
            partition by source_id, customer_id
            order by snapshot_month
        ) as is_active_next_month
    from monthly_with_firm
),

churn_events as (
    -- Customer was active this month but NOT next → churned at month end.
    -- We attribute the churn to THIS month (last active).
    select
        source_id,
        customer_id,
        snapshot_month as cohort_month,
        industry,
        employee_range,
        hq_country,
        is_active,
        (is_active and not is_active_next_month) as churned_this_month
    from with_churn_flag
)

-- Pivot three dimensions into long form so the UI can group by dimension.
select
    source_id,
    cohort_month,
    'industry' as dimension,
    coalesce(nullif(industry, ''), '(unknown)') as value,
    countIf(is_active) as active_customers,
    countIf(churned_this_month) as churned_customers,
    if(
        countIf(is_active) = 0,
        toFloat64(0),
        toFloat64(countIf(churned_this_month)) / toFloat64(countIf(is_active))
    ) as churn_rate
from churn_events
group by source_id, cohort_month, value

union all

select
    source_id,
    cohort_month,
    'employee_range' as dimension,
    coalesce(nullif(employee_range, ''), '(unknown)') as value,
    countIf(is_active) as active_customers,
    countIf(churned_this_month) as churned_customers,
    if(
        countIf(is_active) = 0,
        toFloat64(0),
        toFloat64(countIf(churned_this_month)) / toFloat64(countIf(is_active))
    ) as churn_rate
from churn_events
group by source_id, cohort_month, value

union all

select
    source_id,
    cohort_month,
    'hq_country' as dimension,
    coalesce(nullif(hq_country, ''), '(unknown)') as value,
    countIf(is_active) as active_customers,
    countIf(churned_this_month) as churned_customers,
    if(
        countIf(is_active) = 0,
        toFloat64(0),
        toFloat64(countIf(churned_this_month)) / toFloat64(countIf(is_active))
    ) as churn_rate
from churn_events
group by source_id, cohort_month, value
