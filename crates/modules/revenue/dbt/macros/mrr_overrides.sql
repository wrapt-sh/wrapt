{#
  Live manual MRR overrides (plan DT7c D12a, REV-FR-23): the rows of
  revenue_dict.subscription_mrr_overrides (soft-deleted rows dropped, per source), one per
  subscription window [from_ts, to_ts); to_ts is NULL for an open window. The customer comes from
  the row, or from the subscription when the row has none. Used only by subscription_mrr_events,
  the single place where overrides are applied.
#}
{% macro mrr_overrides() -%}
select
    o.source_id as source_id,
    o.id as override_id,
    o.stripe_subscription_id as subscription_id,
    coalesce(nullIf(o.stripe_customer_id, ''), s.customer_id) as customer_id,
    toInt64(o.mrr_cents) as override_mrr,
    toDateTime(o.effective_from) as from_ts,
    toDateTime(o.effective_to) as to_ts
from (
    select *
    from revenue_dict.subscription_mrr_overrides final
    where is_deleted = 0
) o
left join {{ ref('stg_stripe__subscriptions') }} s
    on o.source_id = s.source_id
   and o.stripe_subscription_id = s.subscription_id
{%- endmacro %}

{#
  Subscriptions held by an override in force today: the window has started
  (`from_ts` on or before today, the day cut of subscription_mrr_events and mrr_daily) and has not
  ended, and the customer is not excluded. An open override outlives a Stripe cancellation (ADR-0073
  As built): such a subscription keeps its override MRR in subscription_mrr although Stripe says
  `canceled`. Returns `select source_id, subscription_id`.
#}
{% macro mrr_override_held() -%}
select distinct o.source_id as source_id, o.subscription_id as subscription_id
from (
    {{ mrr_overrides() }}
) o
where o.customer_id != ''
  and (o.to_ts is null or o.to_ts > o.from_ts)
  and toDate(o.from_ts) <= today()
  and (o.to_ts is null or toDate(o.to_ts) > today())
  and (o.source_id, o.customer_id) not in (
      select source_id, customer_id from ({{ excluded_customers() }})
  )
{%- endmacro %}
