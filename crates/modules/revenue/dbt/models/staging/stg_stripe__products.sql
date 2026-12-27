select
    source_id,
    id as product_id,
    name as product_name,
    JSONExtractBool(payload, 'active')        as active,
    JSONExtractString(payload, 'description') as description,
    CAST(
        JSONExtractKeysAndValues(JSONExtractRaw(payload, 'metadata'), 'String')
        AS Map(String, String)
    ) as product_metadata,
    payload,
    _fetched_at
from (
    select *
    from {{ stripe_source('stripe_products') }}
    order by _fetched_at desc, id desc
    limit 1 by source_id, id
)
where deleted = 0
