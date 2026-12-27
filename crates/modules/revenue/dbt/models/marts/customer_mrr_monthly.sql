{{
    config(
        order_by='(source_id, customer_id, snapshot_month)'
    )
}}

-- Per-customer MRR at each month-end, reconstructed by running-sum over
-- subscription_mrr_events. Month boundaries use toStartOfMonth.
--
-- For every customer with any MRR event, emits one row per month from
-- their first event month through the current month.

with monthly_deltas as (
    -- Sum deltas within each (customer, event_month). MRR and active state
    -- are separate because ChartMogul treats zero-MRR plan states as active.
    select
        source_id,
        customer_id,
        toStartOfMonth(event_ts)                    as event_month,
        toInt64(sum(mrr_delta))                     as delta_in_month,
        toInt64(sum(active_delta))                  as active_delta_in_month
    from {{ ref('subscription_mrr_events') }}
    group by source_id, customer_id, event_month
),

customer_source as (
    select
        source_id,
        customer_id,
        max(if(source = 'invoice_line_replay', 1, 0)) as has_explicit_active_state
    from {{ ref('subscription_mrr_events') }}
    group by source_id, customer_id
),

customer_first_month as (
    select
        source_id,
        customer_id,
        min(event_month)                            as first_month
    from monthly_deltas
    group by source_id, customer_id
),

customer_months as (
    select
        cfm.source_id                               as source_id,
        cfm.customer_id                             as customer_id,
        addMonths(cfm.first_month, n)               as snapshot_month
    from customer_first_month cfm
    array join range(
        0,
        toUInt32(dateDiff('month', cfm.first_month, toStartOfMonth(today())) + 1)
    ) as n
),

months_with_delta as (
    select
        cm.source_id                                as source_id,
        cm.customer_id                              as customer_id,
        cm.snapshot_month                           as snapshot_month,
        coalesce(md.delta_in_month, toInt64(0))     as delta_in_month,
        coalesce(md.active_delta_in_month, toInt64(0)) as active_delta_in_month,
        coalesce(cs.has_explicit_active_state, 0)   as has_explicit_active_state
    from customer_months cm
    left join monthly_deltas md
        on  cm.source_id = md.source_id
       and  cm.customer_id = md.customer_id
       and  cm.snapshot_month = md.event_month
    left join customer_source cs
        on  cm.source_id = cs.source_id
       and  cm.customer_id = cs.customer_id
),

snapshots as (
    select
        source_id,
        customer_id,
        snapshot_month,
        has_explicit_active_state,
        toInt64(sum(delta_in_month) over (
            partition by source_id, customer_id
            order by snapshot_month
            rows between unbounded preceding and current row
        ))                                              as mrr,
        toInt64(sum(active_delta_in_month) over (
            partition by source_id, customer_id
            order by snapshot_month
            rows between unbounded preceding and current row
        ))                                              as active_items
    from months_with_delta
)

select
    source_id,
    customer_id,
    snapshot_month,
    greatest(mrr, toInt64(0)) as mrr,
    greatest(active_items, toInt64(0)) as active_items,
    if(
        has_explicit_active_state = 1,
        greatest(active_items, toInt64(0)) > 0,
        greatest(mrr, toInt64(0)) > 0
    ) as is_active_customer
from snapshots
