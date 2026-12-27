-- Invariant: a customer's chronologically-first MRR event cannot be
-- 'reactivation' (they'd have nothing to reactivate from). It must be 'new'
-- (or, in the rare Stripe anomaly where canceled_at < paid_at on the same
-- subscription, 'churn' — which is stream-ordering weirdness, not a
-- classification bug, and this test correctly stays silent on it).
--
-- Why this test is narrow (only fires on reason='reactivation'): the ASOF JOIN
-- in subscription_mrr_events.sql requires a strictly-prior 'churn' row to
-- label a start as reactivation. The only way a customer's first-ever event
-- could be labeled 'reactivation' is if we mis-ordered events or mis-classified
-- them — both real bugs worth failing CI for.
--
-- Note: 'expansion' / 'contraction' as a customer's first event can
-- legitimately occur when a sub has mid-trial subscription_updates
-- firing `update_events` BEFORE the first paid cycle — an orthogonal
-- semantic nuance not reachable from this invariant. Bug #1 regression
-- is caught by the narrower `first_paid_event_is_new_or_reactivation` test.
with ranked as (
    select
        source_id, customer_id, event_ts, reason,
        row_number() over (
            partition by source_id, customer_id
            order by event_ts
        ) as rn
    from {{ ref('subscription_mrr_events') }}
)
select source_id, customer_id, event_ts, reason
from ranked
where rn = 1 and reason = 'reactivation'
