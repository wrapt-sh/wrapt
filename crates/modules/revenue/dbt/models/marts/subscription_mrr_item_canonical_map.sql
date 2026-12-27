{{
    config(
        order_by='tuple()'
    )
}}

-- Physical Stripe subscription_item_id replacements derived from paired
-- negative/positive proration lines. The MRR event replay uses this to treat
-- plan/interval changes as one logical item state transition.

with negative_proration_lines as (
    select
        source_id,
        invoice_id,
        subscription_id,
        subscription_item_id,
        period_start,
        line_order,
        line_id,
        row_number() over (
            partition by source_id, invoice_id, subscription_id, period_start
            order by line_order, line_id
        ) as pair_rn
    from {{ ref('stg_stripe__invoice_lines') }}
    where invoice_status = 'paid'
      and subscription_id != ''
      and subscription_item_id != ''
      and is_proration = true
      and amount < 0
),

positive_proration_lines as (
    select
        source_id,
        invoice_id,
        subscription_id,
        subscription_item_id,
        period_start,
        line_order,
        line_id,
        row_number() over (
            partition by source_id, invoice_id, subscription_id, period_start
            order by line_order, line_id
        ) as pair_rn
    from {{ ref('stg_stripe__invoice_lines') }}
    where invoice_status = 'paid'
      and subscription_id != ''
      and subscription_item_id != ''
      and (
          is_proration = true
          or billing_reason = 'subscription_update'
      )
      and amount > 0
      and line_recurring_interval in ('day', 'week', 'month', 'year')
      and line_recurring_interval_count > 0
),

item_replacements as (
    select
        p.source_id as source_id,
        p.subscription_id as subscription_id,
        p.subscription_item_id as new_subscription_item_id,
        n.subscription_item_id as old_subscription_item_id,
        min(p.period_start) as first_seen_ts
    from positive_proration_lines p
    inner join negative_proration_lines n
        on p.source_id = n.source_id
       and p.invoice_id = n.invoice_id
       and p.subscription_id = n.subscription_id
       and p.period_start = n.period_start
       and p.pair_rn = n.pair_rn
    where p.subscription_item_id != n.subscription_item_id
    group by
        p.source_id,
        p.subscription_id,
        p.subscription_item_id,
        n.subscription_item_id
),

canonical_map as (
    select
        r1.source_id as source_id,
        r1.subscription_id as subscription_id,
        r1.new_subscription_item_id as subscription_item_id,
        coalesce(
            nullIf(r8.old_subscription_item_id, ''),
            nullIf(r7.old_subscription_item_id, ''),
            nullIf(r6.old_subscription_item_id, ''),
            nullIf(r5.old_subscription_item_id, ''),
            nullIf(r4.old_subscription_item_id, ''),
            nullIf(r3.old_subscription_item_id, ''),
            nullIf(r2.old_subscription_item_id, ''),
            r1.old_subscription_item_id
        ) as canonical_subscription_item_id
    from item_replacements r1
    left join item_replacements r2
        on r1.source_id = r2.source_id
       and r1.subscription_id = r2.subscription_id
       and r1.old_subscription_item_id = r2.new_subscription_item_id
    left join item_replacements r3
        on r2.source_id = r3.source_id
       and r2.subscription_id = r3.subscription_id
       and r2.old_subscription_item_id = r3.new_subscription_item_id
    left join item_replacements r4
        on r3.source_id = r4.source_id
       and r3.subscription_id = r4.subscription_id
       and r3.old_subscription_item_id = r4.new_subscription_item_id
    left join item_replacements r5
        on r4.source_id = r5.source_id
       and r4.subscription_id = r5.subscription_id
       and r4.old_subscription_item_id = r5.new_subscription_item_id
    left join item_replacements r6
        on r5.source_id = r6.source_id
       and r5.subscription_id = r6.subscription_id
       and r5.old_subscription_item_id = r6.new_subscription_item_id
    left join item_replacements r7
        on r6.source_id = r7.source_id
       and r6.subscription_id = r7.subscription_id
       and r6.old_subscription_item_id = r7.new_subscription_item_id
    left join item_replacements r8
        on r7.source_id = r8.source_id
       and r7.subscription_id = r8.subscription_id
       and r7.old_subscription_item_id = r8.new_subscription_item_id
)

select
    source_id,
    subscription_id,
    subscription_item_id,
    canonical_subscription_item_id
from canonical_map
