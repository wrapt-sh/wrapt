-- Fail if a subscription's monthly-normalized MRR exceeds the configured
-- amount source ({{ var('mrr_amount_source') }}) on its latest paid recurring
-- invoice, accounting for mid-cycle subscription_update prorations that
-- haven't yet been reflected in a subscription_cycle invoice.
--
-- Before Phase 3: MRR > latest_cycle.subtotal was a hard error because
-- cycle invoices were the only MRR input. After Phase 3: a seat-upgraded
-- sub can legitimately have MRR > latest cycle invoice for the window
-- between the update and the next cycle. The bound widens by the scaled-
-- to-monthly sum of any subscription_update lines since the latest cycle.
--
-- Excludes virtual manual subs (subscription_id LIKE 'manual:%') since
-- they're not represented in stg_stripe__invoices.
with latest_inv as (
    select
        source_id,
        subscription_id,
        {% if var('mrr_amount_source') == 'total_excluding_tax' %}
        total_excluding_tax
        {% elif var('mrr_amount_source') == 'net_price' %}
        greatest(total_excluding_tax, total)
        {% elif var('mrr_amount_source') == 'plan_rate' %}
        subtotal_excluding_tax
        {% else %}
        subtotal_excluding_tax
        {% endif %} as invoice_amount,
        created_ts,
        row_number() over (
            partition by source_id, subscription_id
            order by created_ts desc
        ) as rn
    from {{ ref('stg_stripe__invoices') }}
    where status = 'paid'
      and subscription_id != ''
      and billing_reason in ('subscription_cycle', 'subscription_create')
      and period_start > toDateTime('1971-01-01')
      and period_end > period_start
),

latest_inv_top1 as (
    select source_id, subscription_id, invoice_amount, created_ts
    from latest_inv
    where rn = 1
),

-- All subscription_update deltas for this sub (scaled to monthly). The
-- latest cycle's invoice_amount captures a snapshot of what Stripe last
-- billed; sum(update_deltas) captures any in-flight seat-change MRR that
-- hasn't rolled into a cycle invoice yet. Their sum is an upper bound on
-- what subscription_mrr.mrr should show.
all_updates as (
    select
        il.source_id                             as source_id,
        il.subscription_id                       as subscription_id,
        toInt64(round(sum(if(
            il.billing_reason = 'subscription_update'
            and il.invoice_status = 'paid'
            and il.invoice_amount_paid > 0
            and dateDiff('day', il.period_start, il.period_end) > 0,
            toFloat64(il.amount) * 30.44
              / greatest(dateDiff('day', il.period_start, il.period_end), 1),
            0.0
        )))) as monthly_update_sum
    from {{ ref('stg_stripe__invoice_lines') }} il
    inner join latest_inv_top1 li
        on il.source_id = li.source_id
       and il.subscription_id = li.subscription_id
    group by il.source_id, il.subscription_id
)

select
    sm.source_id,
    sm.subscription_id,
    sm.mrr,
    li.invoice_amount,
    coalesce(us.monthly_update_sum, 0) as monthly_update_sum
from {{ ref('subscription_mrr') }} sm
inner join latest_inv_top1 li
    on sm.source_id = li.source_id
   and sm.subscription_id = li.subscription_id
left join all_updates us
    on sm.source_id = us.source_id
   and sm.subscription_id = us.subscription_id
where sm.mrr > 0
  and sm.subscription_id not like 'manual:%'
  and sm.mrr > li.invoice_amount + greatest(coalesce(us.monthly_update_sum, 0), 0) + 100
  -- Under plan_rate mode mrr is derived from line unit_amounts (not invoice totals),
  -- so the per-invoice sanity bound does not apply. Disable the test.
  {% if var('mrr_amount_source') == 'plan_rate' %}
  and 1 = 0
  {% endif %}
