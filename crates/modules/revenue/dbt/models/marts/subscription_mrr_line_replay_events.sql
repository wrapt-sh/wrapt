{{
    config(
        order_by='(source_id, subscription_id, event_ts, event_order)'
    )
}}

-- Item-level MRR movements produced by replaying invoice-line state rows.
-- This is the ChartMogul-parity event source behind the `mrr_event_source`
-- feature flag in subscription_mrr_events.

with state_rows_raw as (
    select
        s.source_id as source_id,
        s.customer_id as customer_id,
        s.subscription_id as subscription_id,
        coalesce(
            nullIf(cm.canonical_subscription_item_id, ''),
            s.subscription_item_id
        ) as subscription_item_id,
        s.invoice_id as invoice_id,
        s.line_id as line_id,
        s.line_order as line_order,
        s.state_kind as state_kind,
        s.event_ts as event_ts,
        s.event_order
            + toUInt64(if(
                s.net_state_mrr_cents = 0
                and s.gross_state_mrr_cents = 0
                and s.line_amount = 0,
                500000,
                0
            )) as event_order,
        if(
            s.state_kind = 'cycle_state'
            and s.line_amount = 0
            and s.gross_state_mrr_cents > 0,
            toInt64(0),
            s.net_state_mrr_cents
        ) as current_item_mrr_cents,
        (
            if(
                s.state_kind = 'cycle_state'
                and s.line_amount = 0
                and s.gross_state_mrr_cents > 0,
                toInt64(0),
                s.net_state_mrr_cents
            ) > 0
            or if(
                s.state_kind = 'cycle_state'
                and s.line_amount = 0
                and s.gross_state_mrr_cents > 0,
                toInt64(0),
                s.gross_state_mrr_cents
            ) > 0
            or s.line_amount != 0
        ) as is_mrr_bearing_state,
        (
            s.net_state_mrr_cents = 0
            and s.gross_state_mrr_cents = 0
            and s.line_amount = 0
            and coalesce(p.unit_amount, toInt64(0)) > 0
            and (
                JSONExtractUInt(sub.payload, 'trial_end') = 0
                or s.event_ts >= toDateTime(JSONExtractUInt(sub.payload, 'trial_end'))
            )
        ) as is_paid_zero_state,
        s.line_amount as line_amount,
        s.quantity as quantity,
        s.period_start as period_start,
        s.period_end as period_end,
        s.line_recurring_interval as line_recurring_interval,
        s.line_recurring_interval_count as line_recurring_interval_count
    from {{ ref('stg_stripe__invoice_line_states') }} s
    left join {{ ref('subscription_mrr_item_canonical_map') }} cm
        on s.source_id = cm.source_id
       and s.subscription_id = cm.subscription_id
       and s.subscription_item_id = cm.subscription_item_id
    left join {{ ref('stg_stripe__prices') }} p
        on s.source_id = p.source_id
       and s.price_id = p.price_id
    left join {{ ref('stg_stripe__subscriptions') }} sub
        on s.source_id = sub.source_id
       and s.subscription_id = sub.subscription_id
    where s.state_kind != 'ignored_non_mrr'
),

state_rows as (
    select
        r.source_id,
        r.customer_id,
        r.subscription_id,
        r.subscription_item_id,
        r.invoice_id,
        r.line_id,
        r.line_order,
        r.state_kind,
        r.event_ts,
        r.event_order,
        r.current_item_mrr_cents,
        if(
            r.state_kind = 'non_recurring_gap_state' and r.line_amount < 0,
            toInt8(0),
            toInt8(r.is_mrr_bearing_state or r.is_paid_zero_state)
        ) as current_item_active,
        r.period_start,
        r.period_end,
        r.line_recurring_interval,
        r.line_recurring_interval_count
    from state_rows_raw r
),

latest_item_states as (
    select
        source_id,
        customer_id,
        subscription_id,
        subscription_item_id,
        argMax(current_item_mrr_cents, event_order) as latest_item_mrr_cents,
        argMax(current_item_active, event_order) as latest_item_active,
        max(event_ts) as latest_event_ts,
        max(event_order) as latest_event_order,
        argMax(period_end, event_order) as latest_period_end,
        argMax(line_recurring_interval, event_order) as latest_interval,
        argMax(line_recurring_interval_count, event_order) as latest_interval_count
    from state_rows
    where state_kind != 'proration_old_state'
    group by source_id, customer_id, subscription_id, subscription_item_id
),

terminal_zero_states as (
    select
        lis.source_id,
        lis.customer_id,
        lis.subscription_id,
        lis.subscription_item_id,
        '' as invoice_id,
        concat('terminal:', lis.subscription_item_id) as line_id,
        toUInt32(0) as line_order,
        'terminal_zero_state' as state_kind,
        lis.latest_period_end as event_ts,
        toUInt64(toUnixTimestamp(lis.latest_period_end)) * 1000000000 + 900000000 as event_order,
        toInt64(0) as current_item_mrr_cents,
        toInt8(0) as current_item_active,
        lis.latest_period_end as period_start,
        lis.latest_period_end as period_end,
        lis.latest_interval as line_recurring_interval,
        lis.latest_interval_count as line_recurring_interval_count
    from latest_item_states lis
    inner join {{ ref('stg_stripe__subscriptions') }} s
        on lis.source_id = s.source_id
       and lis.subscription_id = s.subscription_id
    where lis.latest_item_active > 0
      and (
          (
              s.status = 'canceled'
              and (s.canceled_at is not null or s.cancel_at is not null)
              and toYear(coalesce(s.canceled_at, s.cancel_at)) >= 1971
          )
          or (
              {{ var('use_inferred_churn', true) }}
              and s.status != 'canceled'
              and addDays(lis.latest_period_end, {{ var('revenue_stopped_churn_days', 35) }}) < now()
          )
      )
),

all_states as (
    select * from state_rows
    union all
    select * from terminal_zero_states
),

deltas as (
    select
        source_id,
        customer_id,
        subscription_id,
        subscription_item_id,
        invoice_id,
        line_id,
        line_order,
        state_kind,
        event_ts,
        event_order,
        -- Proration old-state rows explain the Stripe invoice pair, but
        -- ChartMogul movements compare the new state to the last actual item
        -- state. Letting old-state rows advance this lag creates cent drift.
        toInt64(argMaxIf(
            current_item_mrr_cents,
            event_order,
            state_kind != 'proration_old_state'
        ) over (
            partition by source_id, subscription_id, subscription_item_id
            order by event_ts, event_order, invoice_id, line_order, line_id
            rows between unbounded preceding and 1 preceding
        )) as previous_item_mrr_cents,
        toInt64(current_item_mrr_cents) as current_item_mrr_cents,
        toInt8(argMaxIf(
            current_item_active,
            event_order,
            state_kind != 'proration_old_state'
        ) over (
            partition by source_id, subscription_id, subscription_item_id
            order by event_ts, event_order, invoice_id, line_order, line_id
            rows between unbounded preceding and 1 preceding
        )) as previous_item_active,
        toInt8(current_item_active) as current_item_active
    from all_states
),

movement_rows as (
    select
        source_id,
        subscription_id,
        customer_id,
        event_ts,
        if(
            state_kind = 'proration_old_state',
            toInt64(0),
            toInt64(current_item_mrr_cents - previous_item_mrr_cents)
        ) as mrr_delta,
        subscription_item_id,
        invoice_id,
        line_id,
        line_order,
        event_order,
        state_kind,
        previous_item_mrr_cents,
        current_item_mrr_cents,
        if(
            state_kind = 'proration_old_state',
            toInt8(0),
            toInt8(current_item_active - previous_item_active)
        ) as active_delta,
        previous_item_active,
        current_item_active
    from deltas
)

select
    source_id,
    subscription_id,
    customer_id,
    event_ts,
    mrr_delta,
    multiIf(
        mrr_delta > 0,
        'expansion',
        mrr_delta < 0,
        'contraction',
        active_delta > 0,
        'expansion',
        'contraction'
    ) as reason,
    'invoice_line_replay' as source,
    subscription_item_id,
    invoice_id,
    line_id,
    line_order,
    event_order,
    state_kind,
    previous_item_mrr_cents,
    current_item_mrr_cents,
    active_delta,
    previous_item_active,
    current_item_active
from movement_rows
where mrr_delta != 0
   or active_delta != 0
