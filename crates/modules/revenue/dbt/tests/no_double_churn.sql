-- Invariant: at most one churn event per (sub, day). Both the explicit
-- `ends` CTE (Stripe canceled_at) and the new `inferred_ends` CTE
-- (revenue-stopped) can fire; they must not fire on the same day for
-- the same subscription.
select
    source_id, subscription_id, toDate(event_ts) as day,
    count(*) as n
from {{ ref('subscription_mrr_events') }}
where reason = 'churn'
group by source_id, subscription_id, day
having n > 1
