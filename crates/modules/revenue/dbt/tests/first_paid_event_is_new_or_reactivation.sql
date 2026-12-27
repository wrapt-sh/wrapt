-- Base-event invariant: for every (source_id, subscription_id) that has a paid recurring
-- cycle with non-zero MRR, the event emitted AT the first-paid-cycle
-- timestamp (paid_cycles.paid_rn=1) must be a start-type event:
--   'new', 'reactivation', or 'renewal_continuation'.
--
-- Before Fix 1 (Gap D): trial-converted subs mis-classified the first paid
-- cycle as 'expansion' in `changes`. This test catches that specifically —
-- it checks the event AT the first-paid-cycle event_ts, not any earlier
-- update_events (which can legitimately fire during extended trials).
--
-- The final subscription_mrr_events model relabels at customer level for
-- ChartMogul parity, so a subscription's first paid event can become an
-- expansion when the customer is already active. This test intentionally
-- targets subscription_mrr_base_events before customer-level relabeling.

with first_paid_cycle_per_sub as (
    -- For Stripe subs: first paid cycle (billing_reason in cycle/create with
    -- non-zero monthly MRR, minimum event_ts). Reconstructed to match the
    -- model's paid_cycles CTE ordering (coalesce(paid_at, created_ts)).
    select
        source_id,
        subscription_id,
        min(coalesce(paid_at, created_ts)) as first_paid_ts
    from {{ ref('stg_stripe__invoices') }}
    where status = 'paid'
      and subscription_id != ''
      and billing_reason in ('subscription_cycle', 'subscription_create')
      and {% if var('mrr_amount_source') == 'total_excluding_tax' %}
    total_excluding_tax > 0
    {% elif var('mrr_amount_source') in ('net_price', 'plan_rate') %}
    -- plan_rate falls back to net_price for tiered-pricing invoices (unit_amount = 0),
    -- so both modes share the same "has MRR" predicate.
    greatest(total_excluding_tax, total) > 0
    {% else %}
    subtotal_excluding_tax > 0
    {% endif %}
    group by source_id, subscription_id

    union all

    -- For virtual subs: first manual_mrr_items row with non-zero monthly MRR.
    select
        source_id,
        virtual_sub_id as subscription_id,
        min(event_ts) as first_paid_ts
    from {{ ref('stg_stripe__manual_mrr_items') }}
    where monthly_mrr_cents > 0
    group by source_id, virtual_sub_id
),
event_at_first_paid as (
    select
        fp.source_id,
        fp.subscription_id,
        fp.first_paid_ts,
        e.reason,
        e.mrr_delta
    from first_paid_cycle_per_sub fp
    inner join {{ ref('subscription_mrr_base_events') }} e
        on e.source_id = fp.source_id
       and e.subscription_id = fp.subscription_id
       and e.event_ts = fp.first_paid_ts
)

select
    source_id,
    subscription_id,
    first_paid_ts,
    reason,
    mrr_delta
from event_at_first_paid
where reason not in ('new', 'reactivation', 'renewal_continuation')
