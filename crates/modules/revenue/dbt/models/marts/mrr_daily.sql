{{
    config(
        order_by = "(source_id, date)"
    )
}}

-- Daily MRR snapshot per (tenant, currency), reconstructed from
-- subscription_mrr_events. Each row represents end-of-day state:
--   mrr                 = sum of running MRR across all subscriptions that
--                         had any event on or before this date
--   active_customers    = distinct customers whose running sum is > 0 on this date
--   active_subscriptions= distinct subs whose running sum is > 0 on this date
--   new/expansion/contraction/churn/reactivation_mrr
--                       = sum of mrr_delta by reason WITHIN this date
--
-- Currency is looked up from the latest paid invoice because
-- subscription_mrr_events carries only cents, not currency. Subs with no
-- paid invoice fall back to the default currency var (fine — they have
-- mrr_delta=0 so they don't move any column).
--
-- Invariant: the latest date's mrr is within rounding tolerance of
-- sum(subscription_mrr.mrr) for the same tenant+currency. A small residual
-- can persist for canceled subs whose last pre-cancel invoice had
-- monthly_mrr=0 (no churn event emitted by subscription_mrr_events.ends,
-- so the running sum stays positive). Tested by
-- mrr_daily_latest_matches_subscription_mrr.

with sub_currency as (
    select
        source_id,
        subscription_id,
        argMax(currency, coalesce(paid_at, created_ts)) as currency
    from {{ ref('stg_stripe__invoices') }}
    where status = 'paid' and subscription_id != ''
    group by source_id, subscription_id
),

daily_deltas as (
    -- Sum deltas within each (tenant, subscription, customer, day).
    -- Currency is assigned per-subscription (not per-day) from sub_currency.
    select
        e.source_id                                 as source_id,
        coalesce(nullIf(c.currency, ''),
                 lower('{{ var("default_currency") }}')) as currency,
        e.subscription_id                           as subscription_id,
        e.customer_id                               as customer_id,
        toDate(e.event_ts)                          as event_date,
        toInt64(sum(e.mrr_delta))                   as delta_in_day,
        toInt64(sum(e.active_delta))                as active_delta_in_day,
        max(if(e.source = 'invoice_line_replay', 1, 0)) as has_explicit_active_state,
        -- new/expansion deltas are always positive by construction
        -- in subscription_mrr_events; abs() is only needed for the
        -- negative reasons (contraction, churn).
        toInt64(sumIf(e.mrr_delta,
                      e.reason = 'new'))            as new_delta,
        toInt64(sumIf(e.mrr_delta,
                      e.reason = 'reactivation'))   as reactivation_delta,
        toInt64(sumIf(e.mrr_delta,
                      e.reason = 'expansion'))      as expansion_delta,
        toInt64(sumIf(abs(e.mrr_delta),
                      e.reason = 'contraction'))    as contraction_delta,
        toInt64(sumIf(abs(e.mrr_delta),
                      e.reason = 'churn'))          as churn_delta
    from {{ ref('subscription_mrr_events') }} e
    left join sub_currency c
        on e.source_id = c.source_id
       and e.subscription_id = c.subscription_id
    group by e.source_id, c.currency, e.subscription_id, e.customer_id, event_date
),

-- Per-subscription spine: every day from first event to today, with
-- running-sum MRR.
sub_first_date as (
    select
        source_id, currency, subscription_id, customer_id,
        min(event_date)                             as first_date,
        max(has_explicit_active_state)              as has_explicit_active_state
    from daily_deltas
    group by source_id, currency, subscription_id, customer_id
),

sub_spine as (
    select
        s.source_id                                 as source_id,
        s.currency                                  as currency,
        s.subscription_id                           as subscription_id,
        s.customer_id                               as customer_id,
        s.has_explicit_active_state                 as has_explicit_active_state,
        addDays(s.first_date, n)                    as d
    from sub_first_date s
    array join range(
        0,
        toUInt32(greatest(dateDiff('day', s.first_date, today()) + 1, 1))
    ) as n
),

sub_daily as (
    select
        sp.source_id                                as source_id,
        sp.currency                                 as currency,
        sp.subscription_id                          as subscription_id,
        sp.customer_id                               as customer_id,
        sp.has_explicit_active_state                as has_explicit_active_state,
        -- Paid seats of the subscription as of the build (the seat projection keeps no history),
        -- so the Overview seats of the latest day equal the customers' paid seats (A2-4).
        toUInt64(coalesce(ss.paid_seats, toUInt64(0))) as paid_seats,
        sp.d                                        as date,
        coalesce(dd.delta_in_day, toInt64(0))       as delta_in_day,
        coalesce(dd.active_delta_in_day, toInt64(0)) as active_delta_in_day,
        coalesce(dd.new_delta, toInt64(0))          as new_delta,
        coalesce(dd.reactivation_delta, toInt64(0)) as reactivation_delta,
        coalesce(dd.expansion_delta, toInt64(0))    as expansion_delta,
        coalesce(dd.contraction_delta, toInt64(0))  as contraction_delta,
        coalesce(dd.churn_delta, toInt64(0))        as churn_delta,
        toInt64(sum(coalesce(dd.delta_in_day, 0)) over (
            partition by sp.source_id, sp.subscription_id
            order by sp.d
            rows between unbounded preceding and current row
        ))                                          as mrr_running,
        toInt64(sum(coalesce(dd.active_delta_in_day, 0)) over (
            partition by sp.source_id, sp.subscription_id
            order by sp.d
            rows between unbounded preceding and current row
        ))                                          as active_items_running
    from sub_spine sp
    left join {{ ref('subscription_seat_summary') }} ss
        on sp.source_id = ss.source_id
       and sp.subscription_id = ss.subscription_id
    left join daily_deltas dd
        on sp.source_id = dd.source_id
       and sp.currency = dd.currency
       and sp.subscription_id = dd.subscription_id
       and sp.d = dd.event_date
)

select
    source_id                                       as source_id,
    date                                            as date,
    currency                                        as currency,
    toInt64(sum(mrr_running))                       as mrr,
    toInt64(sum(mrr_running)) * 12                  as arr,
    -- Counts diverge for multi-sub customers; active_customers <= active_subscriptions.
    toUInt32(uniqExactIf(
        customer_id,
        if(has_explicit_active_state = 1, active_items_running > 0, mrr_running > 0)
    )) as active_customers,
    toUInt32(uniqExactIf(
        subscription_id,
        if(has_explicit_active_state = 1, active_items_running > 0, mrr_running > 0)
    )) as active_subscriptions,
    -- Paid seats of the subscriptions active on the day (same rule as active_subscriptions).
    toUInt32(sumIf(
        paid_seats,
        if(has_explicit_active_state = 1, active_items_running > 0, mrr_running > 0)
    )) as total_quantity,
    toInt64(sum(new_delta))                         as new_mrr,
    toInt64(sum(expansion_delta))                   as expansion_mrr,
    toInt64(sum(contraction_delta))                 as contraction_mrr,
    toInt64(sum(churn_delta))                       as churn_mrr,
    toInt64(sum(reactivation_delta))                as reactivation_mrr
from sub_daily
group by source_id, date, currency
