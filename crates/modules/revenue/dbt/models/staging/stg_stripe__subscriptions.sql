select
    source_id,
    id as subscription_id,
    customer_id,
    status,
    current_period_start,
    current_period_end,
    cancel_at,
    canceled_at,
    created_ts,
    payload
from (
    select *
    from {{ stripe_source('stripe_subscriptions') }}
    order by _fetched_at desc
    limit 1 by source_id, id
)
where deleted = 0
