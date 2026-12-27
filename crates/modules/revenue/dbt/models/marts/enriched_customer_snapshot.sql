-- customer_snapshot decorated with company firmographic fields when an
-- enrichment row exists. LEFT JOIN semantics mean unenriched customers
-- simply get null/default values — the existing customer_snapshot contract
-- stays untouched for every consumer that hasn't opted in yet.
--
-- Structured as (customer × domain mapping) → LEFT JOIN enrichment. The
-- pre-joined CTE is required because dbt-clickhouse's CTAS analyzer trips on
-- 3-way flat LEFT JOINs when ORDER BY references the outermost columns; the
-- CTE wrapper gives the analyzer a flat column set to resolve against.
with customer_domain as (
    select
        cs.source_id,
        cs.customer_id,
        cs.email,
        cs.customer_name,
        cs.customer_created_at,
        cs.status,
        cs.current_mrr,
        cs.current_arr,
        cs.total_quantity,
        cs.raw_total_quantity,
        cs.total_free_seats,
        cs.total_unlimited_lines,
        cs.total_metered_items,
        cs.currency,
        cs.first_subscription_at,
        cs.last_period_end,
        cs.active_subscription_count,
        c.email_domain,
        c.enrichment_domain
    from {{ ref('customer_snapshot') }} cs
    left join {{ ref('stg_stripe__customers') }} c
        on cs.source_id = c.source_id and cs.customer_id = c.customer_id
)

select
    cd.source_id,
    cd.customer_id,
    cd.email,
    cd.customer_name,
    cd.customer_created_at,
    cd.status,
    cd.current_mrr,
    cd.current_arr,
    cd.total_quantity,
    cd.raw_total_quantity,
    cd.total_free_seats,
    cd.total_unlimited_lines,
    cd.total_metered_items,
    cd.currency,
    cd.first_subscription_at,
    cd.last_period_end,
    cd.active_subscription_count,
    cd.email_domain,
    case
        when e.provider != ''      then 'enriched'
        when cd.email_domain = ''  then 'invalid_email'
        else 'pending'
    end as enrichment_status,
    e.provider as enrichment_provider,
    e.company_name,
    e.legal_name,
    e.website,
    e.linkedin_url,
    e.logo_url,
    e.description as company_description,
    e.industry,
    e.subindustry,
    e.employee_count,
    e.employee_range,
    e.annual_revenue_range,
    e.founded_year,
    e.hq_country,
    e.hq_state,
    e.hq_city,
    e.funding_total_usd,
    e.funding_last_round,
    e.tech_stack,
    e.confidence as enrichment_confidence,
    e.resolved_via as enrichment_resolved_via,
    e.enriched_at
from customer_domain cd
left join {{ ref('stg_enrichment__companies') }} e
    on cd.source_id = e.source_id and cd.enrichment_domain = e.email_domain
