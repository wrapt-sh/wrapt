-- Per-active-subscription MRR (plus subscriptions held by a manual override) derived from the subscription_mrr_events stream
-- (source of truth). This model is a snapshot of today's MRR; historical MRR
-- lives in mrr_daily. Invariant (enforced by dbt test
-- mrr_events_sum_matches_current): sum(mrr_delta) per subscription == mrr here.
--
-- Currency comes from the latest paid invoice because subscription_mrr_events
-- does not carry currency (it carries only mrr_delta in cents). Stripe ties
-- currency to the price object, so a subscription has a single currency; the
-- latest-paid lookup is deterministic.

with sub_mrr_from_events as (
    select
        source_id,
        subscription_id,
        customer_id,
        toInt64(sum(mrr_delta))                     as mrr_running
    from {{ ref('subscription_mrr_events') }}
    group by source_id, subscription_id, customer_id
),

latest_paid_currency as (
    select
        source_id,
        subscription_id,
        argMax(currency, coalesce(paid_at, created_ts)) as currency
    from {{ ref('stg_stripe__invoices') }}
    where status = 'paid'
      and subscription_id != ''
    group by source_id, subscription_id
),

-- A subscription whose manual MRR override is in force stays in the snapshot whatever Stripe says:
-- an open override outlives a cancellation (ADR-0073 As built), and subscription_mrr_events (so
-- mrr_daily) keeps its override MRR. Its status stays the Stripe one.
active_subs as (
    select * from {{ ref('stg_stripe__subscriptions') }}
    where (status in ('active', 'trialing', 'past_due')
           and current_period_end > current_period_start)
       or (source_id, subscription_id) in (
           {{ mrr_override_held() }}
       )
),

-- Virtual subscriptions materialized from manual-invoice chains. Status is
-- derived from whether subscription_mrr_events emitted a churn event for
-- this virtual sub: any churn → 'canceled', otherwise 'active'. Fields
-- common with stg_stripe__subscriptions are filled so the UNION below is
-- schema-compatible; seat/item fields default to zero since manual
-- invoices don't carry seat breakdowns.
virtual_sub_status as (
    select
        source_id,
        subscription_id,
        customer_id,
        max(if(reason = 'churn', 1, 0))                    as has_churn,
        min(event_ts)                                      as first_event_ts,
        max(event_ts)                                      as last_event_ts
    from {{ ref('subscription_mrr_events') }}
    where subscription_id like 'manual:%'
    group by source_id, subscription_id, customer_id
),

virtual_subs as (
    select
        source_id,
        subscription_id,
        customer_id,
        if(has_churn = 1, 'canceled', 'active')            as status,
        first_event_ts                                     as current_period_start,
        -- Bogus but safe non-equal end so the active-filter below passes
        last_event_ts + toIntervalYear(1)                  as current_period_end,
        NULL                                               as cancel_at,
        if(has_churn = 1, last_event_ts, NULL)             as canceled_at,
        first_event_ts                                     as created_ts,
        ''                                                 as payload
    from virtual_sub_status
    where has_churn = 0        -- only active virtual subs enter subscription_mrr
),

seat_summary as (
    select * from {{ ref('subscription_seat_summary') }}
),

all_subs as (
    select
        source_id, subscription_id, customer_id, status,
        current_period_start, current_period_end,
        cancel_at, canceled_at, created_ts
    from active_subs
    union all
    select
        source_id, subscription_id, customer_id, status,
        current_period_start, current_period_end,
        cancel_at, canceled_at, created_ts
    from virtual_subs
)

select
    s.source_id                                     as source_id,
    s.subscription_id                               as subscription_id,
    s.customer_id                                   as customer_id,
    s.status                                        as status,
    s.current_period_start                          as current_period_start,
    s.current_period_end                            as current_period_end,
    s.created_ts                                    as subscription_created_at,
    s.canceled_at                                   as canceled_at,
    coalesce(nullIf(cur.currency, ''),
             lower('{{ var("default_currency") }}')) as currency,
    coalesce(e.mrr_running, toInt64(0))             as mrr,
    coalesce(e.mrr_running, toInt64(0)) * 12        as arr,
    -- `quantity` semantic shift: now = paid_seats (excludes free + unlimited + metered).
    -- `raw_quantity` preserves the old naive SUM for callers that need it (segments).
    toUInt32(coalesce(ss.paid_seats, toUInt64(0)))   as quantity,
    toUInt32(coalesce(ss.paid_seats, toUInt64(0)))   as paid_seats,
    toUInt32(coalesce(ss.free_seats, toUInt64(0)))   as free_seats,
    toUInt32(coalesce(ss.unlimited_lines, toUInt64(0))) as unlimited_lines,
    coalesce(ss.unlimited_categories, emptyArrayString()) as unlimited_categories,
    toUInt32(coalesce(ss.metered_items, toUInt64(0))) as metered_items,
    coalesce(
        ss.paid_by_category,
        CAST((emptyArrayString(), emptyArrayUInt64()) AS Map(String, UInt64))
    ) as paid_by_category,
    coalesce(
        ss.free_by_category,
        CAST((emptyArrayString(), emptyArrayUInt64()) AS Map(String, UInt64))
    ) as free_by_category,
    toUInt64(coalesce(ss.raw_quantity, toUInt64(0))) as raw_quantity
from all_subs s
left join sub_mrr_from_events e
    on s.source_id = e.source_id
   and s.subscription_id = e.subscription_id
left join latest_paid_currency cur
    on s.source_id = cur.source_id
   and s.subscription_id = cur.subscription_id
left join seat_summary ss
    on s.source_id = ss.source_id
   and s.subscription_id = ss.subscription_id
