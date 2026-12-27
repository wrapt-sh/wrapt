-- Running subscription MRR must never go negative between events.
--
-- The final-state invariant can pass even when intermediate proration events
-- temporarily overdraw a subscription. Aggregate by timestamp first so same-
-- instant offsetting events are evaluated as one movement.
with event_deltas as (
    select
        source_id,
        subscription_id,
        event_ts,
        toInt64(sum(mrr_delta)) as delta_at_ts
    from {{ ref('subscription_mrr_events') }}
    group by source_id, subscription_id, event_ts
),

running as (
    select
        source_id,
        subscription_id,
        event_ts,
        sum(delta_at_ts) over (
            partition by source_id, subscription_id
            order by event_ts
            rows between unbounded preceding and current row
        ) as running_mrr
    from event_deltas
)

select source_id, subscription_id, event_ts, running_mrr
from running
where running_mrr < 0
