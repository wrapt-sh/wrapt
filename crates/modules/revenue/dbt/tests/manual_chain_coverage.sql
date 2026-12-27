-- Invariant for virtual subscriptions synthesized from manual invoices.
--
-- For every virtual sub `manual:<customer>:<price>`, the sum of mrr_delta
-- from subscription_mrr_events must equal:
--   - subscription_mrr.mrr   if the virtual sub is still active
--   - 0                       if it has churned (the 'ends' event cancels out)
--
-- This mirrors mrr_events_sum_matches_current but with the virtual sub id
-- convention. Tolerance: 2¢ rounding drift.
with events_sum as (
    select source_id, subscription_id,
           toInt64(sum(mrr_delta)) as mrr_from_events
    from {{ ref('subscription_mrr_events') }}
    where subscription_id like 'manual:%'
    group by source_id, subscription_id
),

current_mrr as (
    select source_id, subscription_id, status, mrr
    from {{ ref('subscription_mrr') }}
    where subscription_id like 'manual:%'
)

-- Active virtual subs: running sum must equal current mrr.
select
    cm.source_id,
    cm.subscription_id,
    cm.status,
    cm.mrr                                              as mrr_current,
    coalesce(es.mrr_from_events, toInt64(0))            as mrr_from_events,
    cm.mrr - coalesce(es.mrr_from_events, toInt64(0))   as diff
from current_mrr cm
left join events_sum es
    on cm.source_id = es.source_id
   and cm.subscription_id = es.subscription_id
where cm.status in ('active', 'trialing')
  and abs(cm.mrr - coalesce(es.mrr_from_events, toInt64(0))) > 2

union all

-- Churned virtual subs: running sum must collapse to 0.
select
    es.source_id,
    es.subscription_id,
    'canceled'                                          as status,
    toInt64(0)                                          as mrr_current,
    es.mrr_from_events                                  as mrr_from_events,
    es.mrr_from_events                                  as diff
from events_sum es
left join current_mrr cm
    on es.source_id = cm.source_id
   and es.subscription_id = cm.subscription_id
where cm.subscription_id is null     -- only rows in events but not in current_mrr
  and abs(es.mrr_from_events) > 2
