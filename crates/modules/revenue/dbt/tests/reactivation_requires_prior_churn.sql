-- Invariant: every customer-level 'reactivation' event must be preceded by
-- a historical 'churn' event for the same (tenant, customer). ChartMogul
-- treats a return from zero MRR as reactivation even after long inactive
-- gaps, so this intentionally does not enforce a 30-day window.
--
-- Implementation note: ClickHouse 24.10 does not permit inequality in the
-- JOIN ON clause without `SET allow_experimental_join_condition = 1`.
-- Instead we join on equality only and use maxIf() to conditionally pick
-- the most recent prior churn post-join.
--
-- The base event stream may retag renewal pairs to renewal_continuation.
-- This test accepts either label as prior churn history when the signed
-- delta is negative.
with reactivations as (
    select source_id, customer_id, event_ts as reactivation_ts
    from {{ ref('subscription_mrr_events') }}
    where reason = 'reactivation'
),
churns as (
    select source_id, customer_id, event_ts as churn_ts
    from {{ ref('subscription_mrr_events') }}
    where reason = 'churn'
       or (reason = 'renewal_continuation' and mrr_delta < 0)
),
pairs as (
    select
        r.source_id                                  as source_id,
        r.customer_id                                as customer_id,
        r.reactivation_ts                            as reactivation_ts,
        maxIf(c.churn_ts, c.churn_ts <= r.reactivation_ts) as last_prior_churn_ts
    from reactivations r
    left join churns c
        on c.source_id = r.source_id
       and c.customer_id = r.customer_id
    group by r.source_id, r.customer_id, r.reactivation_ts
)
select source_id, customer_id, reactivation_ts, last_prior_churn_ts
from pairs
where last_prior_churn_ts is null
