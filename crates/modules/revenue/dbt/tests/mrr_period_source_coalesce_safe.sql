-- Fail if any active sub has a latest feeder invoice where BOTH the invoice
-- period and the subscription period are zero/negative. Such a row would
-- divide by zero even with the invoice→subscription fallback in
-- invoice_monthly_mrr.
--
-- The outer filter on subscription period > 0 in subscription_mrr_events.sql
-- already guards against this, so we expect 0 rows. This test makes the
-- invariant explicit — if someone ever relaxes that filter (e.g. to pick
-- up trialing-only subscriptions) they'll get a loud failure instead of
-- a silent crash.
with feeder as (
    select
        i.source_id,
        i.subscription_id,
        dateDiff('day', i.period_start, i.period_end) as inv_days,
        dateDiff('day', s.current_period_start, s.current_period_end) as sub_days,
        row_number() over (
            partition by i.source_id, i.subscription_id
            order by coalesce(i.paid_at, i.created_ts) desc
        ) as rn
    from {{ ref('stg_stripe__invoices') }} i
    inner join {{ ref('stg_stripe__subscriptions') }} s
        on i.source_id = s.source_id and i.subscription_id = s.subscription_id
    where i.status = 'paid'
      and i.subscription_id != ''
      and i.billing_reason in ('subscription_cycle', 'subscription_create')
)
select source_id, subscription_id, inv_days, sub_days
from feeder
where rn = 1
  and inv_days <= 0
  and sub_days <= 0
