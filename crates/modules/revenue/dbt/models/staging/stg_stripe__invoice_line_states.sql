{{
    config(
        materialized='table',
        order_by='(source_id, invoice_id, line_id)'
    )
}}

-- ChartMogul-style invoice-line state declarations.
--
-- This model does not emit movements yet. It turns invoice lines into ordered
-- item MRR states so the mart layer can replay deltas without collapsing
-- same-timestamp proration chains.

with tier_metadata_zero_lines as (
    select distinct
        z.source_id,
        z.invoice_id,
        z.line_id
    from {{ ref('stg_stripe__invoice_lines') }} z
    inner join {{ ref('stg_stripe__invoice_lines') }} p
        on z.source_id = p.source_id
       and z.invoice_id = p.invoice_id
       and z.subscription_id = p.subscription_id
       and coalesce(z.subscription_item_id, '') = coalesce(p.subscription_item_id, '')
       and coalesce(z.price_id, '') = coalesce(p.price_id, '')
       and z.period_start = p.period_start
       and z.period_end = p.period_end
    where z.invoice_status = 'paid'
      and z.subscription_id != ''
      and z.is_proration = false
      and z.amount = 0
      and z.line_unit_amount = 0
      and z.quantity > 0
      and p.invoice_status = 'paid'
      and p.is_proration = false
      and p.amount > 0
),

void_baseline_lines as (
    select distinct
        v.source_id,
        v.invoice_id,
        v.line_id
    from {{ ref('stg_stripe__invoice_lines') }} v
    inner join {{ ref('stg_stripe__invoice_lines') }} p
        on v.source_id = p.source_id
       and v.subscription_id = p.subscription_id
       and v.subscription_item_id = p.subscription_item_id
       and v.period_end = p.period_end
    where v.invoice_status = 'void'
      and v.subscription_id != ''
      and v.subscription_item_id != ''
      and v.is_proration = false
      and v.amount > 0
      and v.line_recurring_interval in ('day', 'week', 'month', 'year')
      and v.line_recurring_interval_count > 0
      and p.invoice_status = 'paid'
      and p.is_proration = true
      and p.amount < 0
      and p.period_start >= v.period_start
),

non_recurring_proration_pairs as (
    select
        source_id,
        invoice_id,
        subscription_id,
        subscription_item_id
    from {{ ref('stg_stripe__invoice_lines') }}
    where invoice_status = 'paid'
      and subscription_id != ''
      and subscription_item_id != ''
      and is_proration = true
      and (
          line_recurring_interval not in ('day', 'week', 'month', 'year')
          or line_recurring_interval_count <= 0
          or line_unit_amount <= 0
      )
    group by source_id, invoice_id, subscription_id, subscription_item_id
    having countIf(amount < 0) = 1
       and countIf(amount > 0) = 1
       and sum(amount) = 0
       and dateDiff('second', min(period_start), max(period_start))
           between 3600 and 259200
),

classified_base as (
    select
        il.source_id as source_id,
        il.invoice_id as invoice_id,
        il.line_id as line_id,
        il.customer_id as customer_id,
        il.subscription_id as subscription_id,
        il.subscription_item_id as subscription_item_id,
        il.price_id as price_id,
        il.amount as amount,
        il.quantity as quantity,
        il.line_unit_amount as line_unit_amount,
        il.line_discount_amount as line_discount_amount,
        il.mrr_discount_amount as mrr_discount_amount,
        il.is_proration as is_proration,
        il.line_recurring_interval as line_recurring_interval,
        il.line_recurring_interval_count as line_recurring_interval_count,
        il.period_start as period_start,
        il.period_end as period_end,
        il.invoice_period_start as invoice_period_start,
        il.invoice_period_end as invoice_period_end,
        il.invoice_created_ts as invoice_created_ts,
        il.line_order as line_order,
        il.is_full_line_source as is_full_line_source,
        nrp.subscription_item_id != '' as is_non_recurring_gap_pair,
        il.line_recurring_interval in ('day', 'week', 'month', 'year')
            and il.line_recurring_interval_count > 0 as is_recurring_line,
        multiIf(
            tm.line_id != '',
            'ignored_non_mrr',
            is_non_recurring_gap_pair,
            'non_recurring_gap_state',
            il.is_proration and il.amount < 0 and is_recurring_line,
            'proration_old_state',
            il.is_proration and il.amount > 0 and is_recurring_line,
            'proration_new_state',
            not il.is_proration and is_recurring_line,
            'cycle_state',
            'ignored_non_mrr'
        ) as state_kind
    from {{ ref('stg_stripe__invoice_lines') }} il
    left join non_recurring_proration_pairs nrp
        on il.source_id = nrp.source_id
       and il.invoice_id = nrp.invoice_id
       and il.subscription_id = nrp.subscription_id
       and il.subscription_item_id = nrp.subscription_item_id
    left join tier_metadata_zero_lines tm
        on il.source_id = tm.source_id
       and il.invoice_id = tm.invoice_id
       and il.line_id = tm.line_id
    left join void_baseline_lines vb
        on il.source_id = vb.source_id
       and il.invoice_id = vb.invoice_id
       and il.line_id = vb.line_id
    where (il.invoice_status = 'paid' or vb.line_id != '')
      and il.subscription_id != ''
),

classified as (
    select
        *,
        multiIf(
            state_kind = 'cycle_state', 0,
            state_kind = 'proration_old_state', 1,
            state_kind = 'non_recurring_gap_state' and amount < 0, 1,
            state_kind = 'proration_new_state', 2,
            state_kind = 'non_recurring_gap_state' and amount > 0, 2,
            9
        ) as state_order
    from classified_base
),

state_math as (
    select
        *,
        greatest(
            multiIf(
                line_recurring_interval = 'day',   toFloat64(line_recurring_interval_count) / 30.44,
                line_recurring_interval = 'week',  toFloat64(line_recurring_interval_count) / 4.3452,
                line_recurring_interval = 'month', toFloat64(line_recurring_interval_count),
                line_recurring_interval = 'year',  toFloat64(line_recurring_interval_count) * 12,
                1.0
            ),
            1.0 / 30.44
        ) as months_per_interval,
        greatest(dateDiff('second', period_start, period_end), 1) as line_period_seconds,
        greatest(
            dateDiff('second', invoice_period_start, invoice_period_end),
            1
        ) as invoice_period_seconds,
        greatest(
            multiIf(
                state_kind = 'non_recurring_gap_state'
                    and line_recurring_interval not in ('day', 'week', 'month', 'year'),
                    toFloat64(30 * 86400),
                line_recurring_interval = 'day',
                    toFloat64(line_recurring_interval_count) * 86400,
                line_recurring_interval = 'week',
                    toFloat64(line_recurring_interval_count) * 7 * 86400,
                line_recurring_interval = 'month',
                    toFloat64(dateDiff(
                        'second',
                        addMonths(period_end, -toInt32(line_recurring_interval_count)),
                        period_end
                    )),
                line_recurring_interval = 'year',
                    toFloat64(dateDiff(
                        'second',
                        addYears(period_end, -toInt32(line_recurring_interval_count)),
                        period_end
                    )),
                toFloat64(dateDiff('second', period_start, period_end))
            ),
            1.0
        ) as full_period_seconds,
        (
            -- Multi-day monthly prorations on subscription invoices should be
            -- scaled by the invoice billing period when Stripe exposes a
            -- plausible monthly billing window. Keep discounted legacy invoices
            -- on the inferred-period path; invoice-level discount allocation is
            -- too coarse there and creates cent drift.
            state_kind in ('proration_old_state', 'proration_new_state')
            and line_recurring_interval = 'month'
            and line_recurring_interval_count = 1
            and dateDiff('second', period_start, period_end) >= 86400
            and mrr_discount_amount = 0
            and toYear(invoice_period_start) > 1970
            and toYear(invoice_period_end) > 1970
            and dateDiff('second', invoice_period_start, invoice_period_end)
                between 25 * 86400 and 35 * 86400
            and dateDiff('second', invoice_period_start, invoice_period_end)
                > dateDiff('second', period_start, period_end)
        ) as use_invoice_period_proration_basis,
        greatest(toInt64(abs(amount)) - toInt64(mrr_discount_amount), toInt64(0)) as net_line_amount_abs,
        if(
            abs(toFloat64(amount)) > 0,
            toFloat64(greatest(toInt64(abs(amount)) - toInt64(mrr_discount_amount), toInt64(0)))
                / abs(toFloat64(amount)),
            1.0
        ) as line_discount_ratio
    from classified
),

calculated as (
    select
        *,
        toInt64(round(
            if(
                line_unit_amount > 0 and quantity > 0,
                toFloat64(quantity) * line_unit_amount / months_per_interval,
                toFloat64(net_line_amount_abs) / months_per_interval
            )
        )) as state_rate_gross_mrr_cents,
        toInt64(round(
            if(
                line_unit_amount > 0 and quantity > 0,
                toFloat64(quantity) * line_unit_amount / months_per_interval * line_discount_ratio,
                toFloat64(net_line_amount_abs) / months_per_interval
            )
        )) as state_rate_net_mrr_cents,
        toInt64(round(
            if(
                is_proration or state_kind = 'non_recurring_gap_state',
                toFloat64(net_line_amount_abs)
                    / greatest(toFloat64(line_period_seconds) / full_period_seconds, 0.000001)
                    / months_per_interval,
                if(
                    line_unit_amount > 0 and quantity > 0,
                    toFloat64(quantity) * line_unit_amount / months_per_interval * line_discount_ratio,
                    toFloat64(net_line_amount_abs) / months_per_interval
                )
            )
        )) as proration_factor_net_mrr_cents,
        toInt64(round(
            if(
                is_proration or state_kind = 'non_recurring_gap_state',
                toFloat64(net_line_amount_abs)
                    / greatest(toFloat64(line_period_seconds) / toFloat64(invoice_period_seconds), 0.000001)
                    / months_per_interval,
                if(
                    line_unit_amount > 0 and quantity > 0,
                    toFloat64(quantity) * line_unit_amount / months_per_interval * line_discount_ratio,
                    toFloat64(net_line_amount_abs) / months_per_interval
                )
            )
        )) as proration_invoice_period_net_mrr_cents,
        if(
            use_invoice_period_proration_basis,
            proration_invoice_period_net_mrr_cents,
            proration_factor_net_mrr_cents
        ) as selected_proration_net_mrr_cents
    from state_math
),

projected as (
    select
        c.source_id as source_id,
        c.customer_id as customer_id,
        c.subscription_id as subscription_id,
        if(c.subscription_item_id != '', c.subscription_item_id, c.line_id) as subscription_item_id,
        c.invoice_id as invoice_id,
        c.line_id as line_id,
        c.line_order as line_order,
        c.state_kind as state_kind,
        if(
            c.state_kind = 'cycle_state',
            greatest(c.period_start, c.invoice_created_ts),
            c.period_start
        ) as event_ts,
        toUInt64(toUnixTimestamp(if(
            c.state_kind = 'cycle_state',
            greatest(c.period_start, c.invoice_created_ts),
            c.period_start
        ))) * 1000000000
          + toUInt64(c.state_order) * 1000000
          + toUInt64(c.line_order) as event_order,
        c.quantity as quantity,
        c.price_id as price_id,
        c.state_rate_gross_mrr_cents as gross_state_mrr_cents,
        greatest(c.state_rate_gross_mrr_cents - c.state_rate_net_mrr_cents, toInt64(0)) as discount_cents,
        multiIf(
            c.state_kind = 'ignored_non_mrr',
                toInt64(0),
            c.state_kind = 'non_recurring_gap_state' and c.amount < 0,
                toInt64(0),
            '{{ var("chartmogul_replay_mrr_basis", "state_rate") }}' = 'proration_factor',
                c.selected_proration_net_mrr_cents,
            c.state_rate_net_mrr_cents
        ) as net_state_mrr_cents,
        c.period_start as period_start,
        c.period_end as period_end,
        c.amount as line_amount,
        c.line_discount_amount as line_discount_amount,
        c.mrr_discount_amount as mrr_discount_amount,
        c.is_proration as is_proration,
        c.line_recurring_interval as line_recurring_interval,
        c.line_recurring_interval_count as line_recurring_interval_count,
        c.is_full_line_source as is_full_line_source
    from calculated c
)

select
    source_id,
    customer_id,
    subscription_id,
    subscription_item_id,
    invoice_id,
    min(line_id) as line_id,
    min(line_order) as line_order,
    state_kind,
    event_ts,
    min(event_order) as event_order,
    toUInt32(sum(quantity)) as quantity,
    any(price_id) as price_id,
    toInt64(sum(gross_state_mrr_cents)) as gross_state_mrr_cents,
    toInt64(sum(discount_cents)) as discount_cents,
    toInt64(sum(net_state_mrr_cents)) as net_state_mrr_cents,
    period_start,
    period_end,
    toInt64(sum(line_amount)) as line_amount,
    toInt64(sum(line_discount_amount)) as line_discount_amount,
    toInt64(sum(mrr_discount_amount)) as mrr_discount_amount,
    toUInt8(max(is_proration)) as is_proration,
    line_recurring_interval,
    line_recurring_interval_count,
    toUInt8(max(is_full_line_source)) as is_full_line_source
from projected
group by
    source_id,
    customer_id,
    subscription_id,
    subscription_item_id,
    invoice_id,
    state_kind,
    event_ts,
    period_start,
    period_end,
    line_recurring_interval,
    line_recurring_interval_count
