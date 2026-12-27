select
    source_id,
    id as item_id,
    subscription_id,
    price_id,
    quantity,
    payload
from (
    select *
    from {{ stripe_source('stripe_subscription_items') }}
    order by _fetched_at desc
    limit 1 by source_id, id
)
where deleted = 0
