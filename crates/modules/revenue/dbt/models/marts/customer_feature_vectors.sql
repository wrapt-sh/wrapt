{{
    config(
        order_by='(source_id, customer_id)'
    )
}}

-- Pre-computed feature vectors for lookalike search.
--
-- Categorical fields stay raw (industry, hq_country, etc.) — the similarity
-- query compares them directly (c.industry = seed.industry) which is cheap
-- and avoids the blow-up of one-hot across thousands of distinct values.
--
-- Numeric fields are z-scored WITHIN the tenant: a large employer at a
-- startup-focused tenant is meaningfully different from a large employer
-- at an enterprise-focused tenant.  Per-tenant normalization is the
-- right default for lookalike search.
--
-- tech_stack is emitted as-is; similarity uses Jaccard overlap, not a
-- one-hot encoding, because the underlying vocabulary is too wide.

with base as (
    select *
    from {{ ref('enriched_customer_snapshot') }}
    where enrichment_status = 'enriched'
),

tenant_stats as (
    -- One row per tenant with the mean/stddev for every numeric feature
    -- we'll normalize. Excludes zeros that mean "unknown" so they don't
    -- pull the mean toward zero.
    select
        source_id,
        avgIf(toFloat64(employee_count), employee_count > 0) as mu_employees,
        stddevPopIf(toFloat64(employee_count), employee_count > 0) as sd_employees,
        avgIf(toFloat64(founded_year), founded_year > 1800) as mu_founded,
        stddevPopIf(toFloat64(founded_year), founded_year > 1800) as sd_founded,
        avgIf(toFloat64(funding_total_usd), funding_total_usd > 0) as mu_funding,
        stddevPopIf(toFloat64(funding_total_usd), funding_total_usd > 0) as sd_funding,
        avgIf(toFloat64(current_mrr), current_mrr > 0) as mu_mrr,
        stddevPopIf(toFloat64(current_mrr), current_mrr > 0) as sd_mrr,
        avgIf(toFloat64(total_quantity), total_quantity > 0) as mu_quantity,
        stddevPopIf(toFloat64(total_quantity), total_quantity > 0) as sd_quantity
    from base
    group by source_id
)

select
    b.source_id,
    b.customer_id,
    b.customer_name,
    b.status,
    b.current_mrr,

    -- Raw categoricals (empty-string means unknown; similarity function
    -- downweights empty-string matches).
    b.industry,
    b.subindustry,
    b.employee_range,
    b.annual_revenue_range,
    b.funding_last_round,
    b.hq_country,
    b.hq_state,

    -- Log-then-zscore: heavy-tailed distributions (funding, MRR) are
    -- dominated by a few huge values without the log.
    toFloat32(
        if(
            b.employee_count > 0 and ts.sd_employees > 0,
            (log1p(toFloat64(b.employee_count)) - log1p(ts.mu_employees)) / log1p(ts.sd_employees + 1),
            0.0
        )
    ) as z_employees,

    toFloat32(
        if(
            b.founded_year > 1800 and ts.sd_founded > 0,
            (toFloat64(b.founded_year) - ts.mu_founded) / ts.sd_founded,
            0.0
        )
    ) as z_founded,

    toFloat32(
        if(
            b.funding_total_usd > 0 and ts.sd_funding > 0,
            (log1p(toFloat64(b.funding_total_usd)) - log1p(ts.mu_funding)) / log1p(ts.sd_funding + 1),
            0.0
        )
    ) as z_funding,

    toFloat32(
        if(
            b.current_mrr > 0 and ts.sd_mrr > 0,
            (log1p(toFloat64(b.current_mrr)) - log1p(ts.mu_mrr)) / log1p(ts.sd_mrr + 1),
            0.0
        )
    ) as z_mrr,

    toFloat32(
        if(
            b.total_quantity > 0 and ts.sd_quantity > 0,
            (log1p(toFloat64(b.total_quantity)) - log1p(ts.mu_quantity)) / log1p(ts.sd_quantity + 1),
            0.0
        )
    ) as z_quantity,

    b.tech_stack
from base b
left join tenant_stats ts using (source_id)
