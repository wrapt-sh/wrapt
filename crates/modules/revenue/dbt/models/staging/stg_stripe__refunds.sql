-- Source of truth for refunds going forward. Replaces reliance on
-- stripe_charges.amount_refunded (which is a derived column on the charge
-- and can miss partial/delayed refunds recorded out-of-band).
select
    source_id,
    id as refund_id,
    charge_id,
    amount,
    currency,
    status,
    reason,
    balance_transaction_id,
    created_ts,
    payload
from (
    select *
    from {{ stripe_source('stripe_refunds') }}
    order by _fetched_at desc
    limit 1 by source_id, id
)
where deleted = 0
