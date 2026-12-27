-- Latest enrichment row per (tenant, email_domain). The worker appends a new
-- row to raw.company_enrichment on every successful refresh; dedup picks the
-- highest-confidence then most-recent row. Keeps behavior consistent with
-- the LIMIT 1 BY pattern used by stg_stripe__customers.
select
    source_id,
    email_domain,
    provider,
    company_name,
    legal_name,
    website,
    linkedin_url,
    logo_url,
    description,
    industry,
    subindustry,
    employee_count,
    employee_range,
    founded_year,
    annual_revenue_range,
    funding_total_usd,
    funding_last_date,
    funding_last_round,
    tech_stack,
    hq_country,
    hq_state,
    hq_city,
    confidence,
    resolved_via,
    enriched_at
from {{ source('enrichment_raw', 'company_enrichment') }}
order by confidence desc, enriched_at desc, _fetched_at desc
limit 1 by source_id, email_domain
