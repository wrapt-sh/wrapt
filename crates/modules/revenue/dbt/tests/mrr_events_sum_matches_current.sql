-- For every currently-active subscription, the running sum of mrr_delta from
-- subscription_mrr_events must equal that subscription's current mrr in
-- subscription_mrr (within 1¢ for rounding drift).
with events_sum as (
    select source_id, subscription_id,
           toInt64(sum(mrr_delta)) as mrr_from_events
    from {{ ref('subscription_mrr_events') }}
    group by source_id, subscription_id
)

select
    sm.source_id,
    sm.subscription_id,
    sm.mrr       as mrr_current,
    coalesce(es.mrr_from_events, 0) as mrr_from_events,
    sm.mrr - coalesce(es.mrr_from_events, 0) as diff
from {{ ref('subscription_mrr') }} sm
left join events_sum es
    on sm.source_id = es.source_id and sm.subscription_id = es.subscription_id
-- Every row of subscription_mrr: active subscriptions and those held by an override in force.
where sm.mrr > 0
  and abs(sm.mrr - coalesce(es.mrr_from_events, 0)) > 1
