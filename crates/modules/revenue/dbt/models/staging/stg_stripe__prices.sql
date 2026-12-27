select
    source_id,
    id as price_id,
    product_id,
    unit_amount,
    currency,
    recurring_interval,
    recurring_interval_count,
    JSONExtractString(payload, 'recurring', 'usage_type') as usage_type,
    JSONExtractString(payload, 'billing_scheme')          as billing_scheme,
    JSONExtractString(payload, 'type')                    as price_type,
    JSONExtractString(payload, 'nickname')                as nickname,
    JSONExtractString(payload, 'lookup_key')              as lookup_key,
    CAST(
        JSONExtractKeysAndValues(JSONExtractRaw(payload, 'metadata'), 'String')
        AS Map(String, String)
    ) as price_metadata,
    payload,
    _fetched_at
from (
    select *
    from {{ stripe_source('stripe_prices') }}
    order by _fetched_at desc, id desc
    limit 1 by source_id, id
)
where deleted = 0
