{{
    config(
        order_by = "(source_id, event_ts)"
    )
}}

-- Legacy event shape used by the API churn/gross-churn endpoints.
-- Columns (movement_type, mrr_before, mrr_after, mrr_delta, ...) are preserved
-- for backward compatibility. New code should consume subscription_mrr_events
-- directly.
--
-- movement_type mapping:
--   subscription_mrr_events.reason 'new'          -> 'new_business'
--   subscription_mrr_events.reason 'reactivation' -> 'reactivation'
--   subscription_mrr_events.reason 'expansion'    -> 'expansion'
--   subscription_mrr_events.reason 'contraction'  -> 'contraction'
--   subscription_mrr_events.reason 'churn'        -> 'churn'
--
-- `renewal_continuation` events (Phase 5 annual-renewal pair collapse)
-- are EXCLUDED from this output — they're bookkeeping entries that
-- preserve the per-sub running-sum invariant but aren't user-visible
-- movements. Running-sum windows still include them so mrr_before is
-- correct for subsequent real events.
--
-- Notes:
--   * currency is NULL for churn rows (not in subscription_mrr, which filters
--     to active/trialing); resolved to '' via coalesce in the final select.
--   * Window ORDER BY uses (event_ts, reason) as a deterministic tiebreaker
--     so mrr_before values are reproducible across dbt runs.

with events_with_prior as (
    select
        source_id,
        subscription_id,
        customer_id,
        event_ts,
        reason,
        mrr_delta,
        -- running MRR BEFORE this event
        toInt64(sum(mrr_delta) over (
            partition by source_id, subscription_id
            order by event_ts, reason
            rows between unbounded preceding and 1 preceding
        ))                                          as mrr_before_raw
    from {{ ref('subscription_mrr_events') }}
),

items_quantity as (
    select
        source_id,
        subscription_id,
        sum(quantity)                               as total_quantity
    from {{ ref('stg_stripe__subscription_items') }}
    group by source_id, subscription_id
)

select
    e.source_id                                     as source_id,
    e.event_ts                                      as event_ts,
    e.customer_id                                   as customer_id,
    e.subscription_id                               as subscription_id,
    case e.reason
        when 'new'          then 'new_business'
        when 'reactivation' then 'reactivation'
        when 'expansion'    then 'expansion'
        when 'contraction'  then 'contraction'
        when 'churn'        then 'churn'
        else e.reason
    end                                             as movement_type,
    toInt64(coalesce(e.mrr_before_raw, 0))          as mrr_before,
    toInt64(coalesce(e.mrr_before_raw, 0) + e.mrr_delta) as mrr_after,
    toInt64(e.mrr_delta)                            as mrr_delta,
    toUInt32(coalesce(q.total_quantity, 0))         as quantity_before,
    toUInt32(coalesce(q.total_quantity, 0))         as quantity_after,
    toInt32(0)                                      as quantity_delta,
    coalesce(m.currency, '')                        as currency
from events_with_prior e
left join items_quantity q
    on e.source_id = q.source_id and e.subscription_id = q.subscription_id
left join {{ ref('subscription_mrr') }} m
    on e.source_id = m.source_id and e.subscription_id = m.subscription_id
where e.reason != 'renewal_continuation'
