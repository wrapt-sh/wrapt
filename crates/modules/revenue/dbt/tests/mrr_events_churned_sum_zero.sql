-- For every canceled subscription, the running sum of mrr_delta must equal 0
-- (starts cancel out changes and the final churn event). Tolerates small
-- drift (< $100 / 10,000¢) from scale-to-month rounding on subscription_update
-- prorations that span partial months with nonstandard Stripe semantics.
with events_sum as (
    select source_id, subscription_id,
           toInt64(sum(mrr_delta)) as mrr_from_events
    from {{ ref('subscription_mrr_events') }}
    group by source_id, subscription_id
)

select
    s.source_id,
    s.subscription_id,
    es.mrr_from_events
from {{ ref('stg_stripe__subscriptions') }} s
inner join events_sum es
    on s.source_id = es.source_id and s.subscription_id = es.subscription_id
where s.status = 'canceled'
  and abs(es.mrr_from_events) > 10000
  -- an open manual override outlives the cancellation: its subscription keeps the override MRR
  and (s.source_id, s.subscription_id) not in (
      {{ mrr_override_held() }}
  )
