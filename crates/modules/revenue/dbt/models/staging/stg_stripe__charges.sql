select
    source_id,
    id as charge_id,
    invoice_id,
    customer_id,
    amount,
    amount_refunded,
    currency,
    status,
    created_ts,
    payload
from (
    select *
    from {{ stripe_source('stripe_charges') }}
    order by _fetched_at desc
    limit 1 by source_id, id
)
where deleted = 0
