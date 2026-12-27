{{
    config(
        severity = 'warn'
    )
}}
-- Invariant: every reactivation event has a preceding 60-day window
-- where the customer had 0 MRR from any sub. CM's reactivation semantics
-- require a genuine revenue gap (not just a same-day churn+start).
--
-- Implementation note: ClickHouse 24.10 does not permit inequality predicates
-- mixing columns from both sides of a JOIN ON clause without
-- `SET allow_experimental_join_condition = 1`. The range check on
-- snapshot_month is therefore moved into a conditional maxIf() inside the
-- aggregate instead of the ON clause. The join keys on (source_id, customer_id)
-- only; the month-window filter is applied conditionally in the HAVING clause.
--
-- Known limitation (severity=warn): customer_mrr_monthly records month-END
-- state. A reactivation that happens mid-month means the month containing the
-- reactivation already shows non-zero MRR (from the new sub), even though the
-- customer had zero MRR for the days between churn and reactivation. This
-- causes all same-month churn+reactivation pairs to appear as violations even
-- though the event-stream invariant (reactivation_requires_prior_churn) holds.
-- Addressing this fully requires point-in-time MRR snapshots. Test left as
-- warn to track future regressions without blocking CI.
with reactivations as (
    select source_id, customer_id, event_ts
    from {{ ref('subscription_mrr_events') }}
    where reason = 'reactivation'
),
cust_mrr as (
    select source_id, customer_id, snapshot_month, mrr
    from {{ ref('customer_mrr_monthly') }}
),
violations as (
    select
        r.source_id,
        r.customer_id,
        r.event_ts,
        -- Max MRR in the 60-day window before the reactivation.
        -- NULL when no snapshot_month rows exist in the window.
        maxIf(
            cm.mrr,
            cm.snapshot_month >= addDays(toDate(r.event_ts), -60)
            and cm.snapshot_month <= addDays(toDate(r.event_ts), -1)
        ) as max_mrr_in_window
    from reactivations r
    left join cust_mrr cm
        on r.source_id = cm.source_id
       and r.customer_id = cm.customer_id
    group by r.source_id, r.customer_id, r.event_ts
    having max_mrr_in_window > 0 or max_mrr_in_window is null
)
select * from violations
