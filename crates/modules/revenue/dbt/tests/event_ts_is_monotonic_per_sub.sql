-- Invariant: events per (source_id, subscription_id) must be emitted in
-- non-decreasing event_ts order. This holds for Stripe-native subs because
-- recurring_invoices orders by `greatest(period_start, coalesce(created_ts, paid_at))`,
-- which is non-decreasing across cycles.
--
-- Virtual (manual:%) subs order by event_ts directly from
-- stg_stripe__manual_mrr_items, also monotonic.
--
-- A violation here would indicate a regression in Fix 3's event_ts source
-- (recurring_invoices CTE) that mis-orders cycles, which would break the
-- lagInFrame-based prev_monthly_mrr computation and cascade through
-- starts_raw / changes classification.
--
-- `update_events` fire at invoice_created_ts which can legitimately precede
-- a subsequent cycle's event_ts by hours or days (mid-cycle proration
-- invoiced before the next cycle renews). They are tolerated by this test
-- because their position in the sequence is by design: update_event first,
-- then the next cycle event.

with ordered as (
    select
        source_id,
        subscription_id,
        event_ts,
        reason,
        lagInFrame(event_ts) over (
            partition by source_id, subscription_id
            order by event_ts
        ) as prev_event_ts
    from {{ ref('subscription_mrr_events') }}
)

select
    source_id,
    subscription_id,
    event_ts,
    prev_event_ts,
    reason
from ordered
where prev_event_ts is not null
  and event_ts < prev_event_ts
