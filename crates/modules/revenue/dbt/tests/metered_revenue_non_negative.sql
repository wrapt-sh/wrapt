-- Metered revenue amounts must never be negative. A negative value would
-- indicate either a credit-note line leaking into the filter, a staging
-- extraction bug, or a broken invoice payload.

select
    source_id,
    date,
    plan_key,
    paid_amount_cents,
    open_amount_cents
from {{ ref('metered_revenue_daily') }}
where paid_amount_cents < 0
   or open_amount_cents < 0
