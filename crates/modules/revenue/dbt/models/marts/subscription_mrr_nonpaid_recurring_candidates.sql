{{
    config(
        order_by='tuple()'
    )
}}

-- Active subscription recurring invoices that ChartMogul treats as MRR state
-- even though Stripe has not marked them paid. Kept as a small physical mart
-- so the customer-level event wrapper can stay lightweight and avoid
-- ClickHouse CTE expansion limits in the heavy base model.

select
    i.source_id as source_id,
    i.subscription_id as subscription_id,
    i.customer_id as customer_id,
    i.invoice_id as invoice_id,
    i.status as invoice_status,
    i.billing_reason,
    assumeNotNull(greatest(
        i.period_start,
        coalesce(i.created_ts, i.paid_at)
    )) as event_ts,
    i.period_start,
    i.period_end,
    {{ invoice_monthly_mrr('i', 's') }} as monthly_mrr
from {{ ref('stg_stripe__invoices') }} i
inner join {{ ref('stg_stripe__subscriptions') }} s
    on i.source_id = s.source_id
   and i.subscription_id = s.subscription_id
left join {{ ref('stg_stripe__invoice_plan_rates') }} il_rates
    on i.source_id = il_rates.source_id
   and i.invoice_id = il_rates.invoice_id
where i.status in ('open', 'void')
  and s.status in ('active', 'past_due')
  and i.subscription_id != ''
  and i.billing_reason in ('subscription_cycle', 'subscription_create')
  and s.current_period_end > s.current_period_start
  and greatest(
      toInt64(i.total_excluding_tax),
      toInt64(i.total),
      toInt64(i.amount_due)
  ) > 0
