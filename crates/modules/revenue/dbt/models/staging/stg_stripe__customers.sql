-- Derive an `enrichment_domain` that mirrors the worker's resolve_identity
-- waterfall (metadata.company_domain → metadata.website → email domain).
-- This is the key the enriched_customer_snapshot mart joins on, so
-- metadata-override customers surface correctly.
select
    source_id,
    id as customer_id,
    email,
    {{ email_domain('email') }} as email_domain,
    coalesce(
        nullif(lower(trim(JSONExtractString(payload, 'metadata', 'company_domain'))), ''),
        nullif(
            lower(trim(
                replaceRegexpOne(
                    JSONExtractString(payload, 'metadata', 'website'),
                    '^https?://(www\\.)?',
                    ''
                )
            )),
            ''
        ),
        {{ email_domain('email') }}
    ) as enrichment_domain,
    name as customer_name,
    created_ts,
    payload
from (
    select *
    from {{ stripe_source('stripe_customers') }}
    order by _fetched_at desc
    limit 1 by source_id, id
)
where deleted = 0
