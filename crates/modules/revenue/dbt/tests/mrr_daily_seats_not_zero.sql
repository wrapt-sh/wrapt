-- A2-4: mrr_daily.total_quantity (the Overview seats) was hard-coded to 0. On the latest day it
-- must be positive for every (source, currency) whose subscriptions hold paid seats, 
with daily_latest as (
    select source_id, currency, total_quantity
    from {{ ref('mrr_daily') }}
    where (source_id, date) in (
        select source_id, max(date) from {{ ref('mrr_daily') }} group by source_id
    )
),
snapshot as (
    select source_id, currency, toUInt64(sum(paid_seats)) as paid
    from {{ ref('subscription_mrr') }}
    where mrr > 0
    group by source_id, currency
)
select d.source_id, d.currency, d.total_quantity, s.paid
from daily_latest d
inner join snapshot s on d.source_id = s.source_id and d.currency = s.currency
where s.paid > 0 and d.total_quantity = 0
