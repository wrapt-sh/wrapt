-- One row per Stripe invoice line item.
--
-- Preferred source: raw `stripe_invoice_lines`, populated from embedded invoice
-- lines plus the invoice-lines endpoint for invoices with lines.has_more=true.
-- Migration fallback: invoices that do not yet have normalized raw lines are
-- expanded from `stripe_invoices.payload.lines.data[]` so existing environments
-- keep working while the seed job catches up.
{{ config(
    materialized='table',
    order_by='(source_id, invoice_id, line_id)',
    query_settings={
        'max_block_size': 20000,
        'max_insert_block_size': 20000,
        'max_threads': 4,
        'max_bytes_before_external_sort': 2000000000,
        'max_bytes_before_external_group_by': 2000000000,
    }
) }}

with latest_invoice_lines as (
    select
        source_id,
        id as raw_line_id,
        invoice_id,
        customer_id as raw_customer_id,
        subscription_id as raw_subscription_id,
        subscription_item_id as raw_subscription_item_id,
        price_id as raw_price_id,
        amount as raw_amount,
        currency as raw_currency,
        quantity as raw_quantity,
        period_start as raw_period_start,
        period_end as raw_period_end,
        line_order as source_line_order,
        payload as line_json,
        1 as is_full_line_source
    from (
        select *
        from {{ stripe_source('stripe_invoice_lines') }}
        order by _fetched_at desc
        limit 1 by source_id, invoice_id, id
    )
    where deleted = 0
),

normalized_invoice_ids as (
    select distinct source_id, invoice_id
    from latest_invoice_lines
),

latest_invoices as (
    select
        source_id,
        id as invoice_id,
        customer_id,
        subscription_id,
        status as invoice_status,
        currency as invoice_currency,
        created_ts as invoice_created_ts,
        amount_paid as invoice_amount_paid,
        payload
    from (
        select *
        from {{ stripe_source('stripe_invoices') }}
        order by _fetched_at desc
        limit 1 by source_id, id
    )
    where deleted = 0
),

embedded_invoice_arrays as (
    select
        i.source_id,
        i.invoice_id,
        i.customer_id,
        i.subscription_id,
        i.invoice_currency,
        JSONExtractUInt(i.payload, 'period_start') as invoice_period_start_ts,
        JSONExtractUInt(i.payload, 'period_end') as invoice_period_end_ts,
        JSONExtractArrayRaw(i.payload, 'lines', 'data') as line_json_arr
    from latest_invoices i
    left join normalized_invoice_ids n
        on i.source_id = n.source_id
       and i.invoice_id = n.invoice_id
    where n.invoice_id = ''
),

embedded_invoice_lines as (
    select
        source_id,
        JSONExtractString(line_json, 'id') as raw_line_id,
        invoice_id,
        coalesce(
            nullIf(JSONExtractString(line_json, 'customer'), ''),
            customer_id
        ) as raw_customer_id,
        coalesce(
            nullIf(JSONExtractString(line_json, 'subscription'), ''),
            subscription_id
        ) as raw_subscription_id,
        JSONExtractString(line_json, 'subscription_item') as raw_subscription_item_id,
        JSONExtractString(line_json, 'price', 'id') as raw_price_id,
        JSONExtractInt(line_json, 'amount') as raw_amount,
        coalesce(
            nullIf(JSONExtractString(line_json, 'currency'), ''),
            invoice_currency
        ) as raw_currency,
        toUInt32(JSONExtractUInt(line_json, 'quantity')) as raw_quantity,
        toDateTime(
            if(
                JSONExtractUInt(line_json, 'period', 'start') > 0,
                JSONExtractUInt(line_json, 'period', 'start'),
                invoice_period_start_ts
            )
        ) as raw_period_start,
        toDateTime(
            if(
                JSONExtractUInt(line_json, 'period', 'end') > 0,
                JSONExtractUInt(line_json, 'period', 'end'),
                invoice_period_end_ts
            )
        ) as raw_period_end,
        toUInt32(source_line_order_raw) as source_line_order,
        line_json,
        0 as is_full_line_source
    from embedded_invoice_arrays
    array join
        line_json_arr as line_json,
        arrayEnumerate(line_json_arr) as source_line_order_raw
),

line_source as (
    select * from latest_invoice_lines
    union all
    select * from embedded_invoice_lines
),

extracted as (
    select
        ls.source_id,
        ls.invoice_id,
        coalesce(nullIf(ls.raw_line_id, ''), JSONExtractString(ls.line_json, 'id')) as line_id,
        coalesce(
            nullIf(ls.raw_customer_id, ''),
            nullIf(JSONExtractString(ls.line_json, 'customer'), ''),
            i.customer_id
        ) as customer_id,
        coalesce(
            nullIf(ls.raw_subscription_id, ''),
            nullIf(JSONExtractString(ls.line_json, 'subscription'), ''),
            i.subscription_id
        ) as subscription_id,
        coalesce(
            nullIf(ls.raw_subscription_item_id, ''),
            nullIf(JSONExtractString(ls.line_json, 'subscription_item'), ''),
            nullIf(
                JSONExtractString(
                    ls.line_json,
                    'parent',
                    'subscription_item_details',
                    'subscription_item'
                ),
                ''
            )
        ) as subscription_item_id,
        nullIf(
            JSONExtractString(
                ls.line_json,
                'parent',
                'subscription_item_details',
                'subscription_item'
            ),
            ''
        ) as parent_subscription_item_id,
        coalesce(
            nullIf(ls.raw_price_id, ''),
            nullIf(JSONExtractString(ls.line_json, 'price', 'id'), ''),
            nullIf(JSONExtractString(ls.line_json, 'pricing', 'price_details', 'price'), '')
        ) as price_id,
        coalesce(
            nullIf(JSONExtractString(ls.line_json, 'type'), ''),
            if(
                coalesce(
                    nullIf(ls.raw_price_id, ''),
                    nullIf(JSONExtractString(ls.line_json, 'price', 'id'), ''),
                    nullIf(JSONExtractString(ls.line_json, 'pricing', 'price_details', 'price'), '')
                ) != '',
                'subscription',
                ''
            )
        ) as line_type,
        ls.raw_amount as amount,
        ls.raw_quantity as quantity,
        JSONExtractInt(ls.line_json, 'price', 'unit_amount') as line_unit_amount,
        arraySum(arrayMap(
            d -> JSONExtractInt(d, 'amount'),
            JSONExtractArrayRaw(ls.line_json, 'discount_amounts')
        )) as line_discount_amount,
        JSONExtractBool(ls.line_json, 'proration') as legacy_is_proration,
        JSONExtractBool(
            ls.line_json,
            'parent',
            'invoice_item_details',
            'proration'
        ) as parent_invoice_item_proration,
        JSONExtractBool(
            ls.line_json,
            'parent',
            'subscription_item_details',
            'proration'
        ) as parent_subscription_item_proration,
        (
            legacy_is_proration
            or parent_invoice_item_proration
            or parent_subscription_item_proration
        ) as is_proration,
        JSONExtractString(ls.line_json, 'price', 'recurring', 'interval') as line_recurring_interval,
        toUInt32(JSONExtractUInt(ls.line_json, 'price', 'recurring', 'interval_count')) as line_recurring_interval_count,
        if(
            toYear(ls.raw_period_start) > 1970,
            ls.raw_period_start,
            i.period_start
        ) as period_start,
        if(
            toYear(ls.raw_period_end) > 1970,
            ls.raw_period_end,
            i.period_end
        ) as period_end,
        i.period_start as invoice_period_start,
        i.period_end as invoice_period_end,
        i.status as invoice_status,
        i.billing_reason,
        coalesce(nullIf(ls.raw_currency, ''), i.currency) as currency,
        i.created_ts as invoice_created_ts,
        i.amount_paid as invoice_amount_paid,
        i.discount_amount as invoice_discount_amount,
        if(
            JSONHas(ls.line_json, 'amount_excluding_tax'),
            JSONExtractInt(ls.line_json, 'amount_excluding_tax'),
            ls.raw_amount
        ) as line_amount_excluding_tax,
        ls.source_line_order,
        ls.is_full_line_source,
        ls.line_json
    from line_source ls
    inner join {{ ref('stg_stripe__invoices') }} i
        on ls.source_id = i.source_id
       and ls.invoice_id = i.invoice_id
),

discount_context as (
    select
        *,
        sum(line_discount_amount) over (
            partition by source_id, invoice_id
        ) as invoice_line_discount_amount,
        greatest(
            toInt64(invoice_discount_amount)
              - sum(line_discount_amount) over (
                    partition by source_id, invoice_id
                ),
            toInt64(0)
        ) as invoice_unallocated_discount_amount,
        sum(if(
            line_recurring_interval in ('day', 'week', 'month', 'year')
                and line_recurring_interval_count > 0
                and amount > 0,
            greatest(toInt64(line_amount_excluding_tax), toInt64(amount), toInt64(0)),
            toInt64(0)
        )) over (
            partition by source_id, invoice_id
        ) as invoice_positive_recurring_amount,
        sum(if(
            line_recurring_interval in ('day', 'week', 'month', 'year')
                and line_recurring_interval_count > 0
                and is_proration = false
                and line_discount_amount = 0
                and amount > 0,
            greatest(toInt64(line_amount_excluding_tax), toInt64(amount), toInt64(0)),
            toInt64(0)
        )) over (
            partition by source_id, invoice_id
        ) as invoice_positive_undiscounted_cycle_amount
    from extracted
)

select
    source_id,
    invoice_id,
    line_id,
    customer_id,
    subscription_id,
    subscription_item_id,
    parent_subscription_item_id,
    price_id,
    line_type,
    amount,
    quantity,
    line_unit_amount,
    line_discount_amount as discount_amount,
    line_discount_amount,
    if(
        line_discount_amount > 0,
        toInt64(line_discount_amount),
        if(
            invoice_unallocated_discount_amount > 0
            and invoice_positive_undiscounted_cycle_amount > 0
            and line_recurring_interval in ('day', 'week', 'month', 'year')
            and line_recurring_interval_count > 0
            and is_proration = false
            and amount > 0,
            toInt64(round(
                invoice_unallocated_discount_amount
                * greatest(toFloat64(line_amount_excluding_tax), toFloat64(amount), 0.0)
                / toFloat64(invoice_positive_undiscounted_cycle_amount)
            )),
            if(
                invoice_unallocated_discount_amount > 0
                and invoice_positive_recurring_amount > 0
                and line_recurring_interval in ('day', 'week', 'month', 'year')
                and line_recurring_interval_count > 0
                and amount > 0,
                toInt64(round(
                    invoice_unallocated_discount_amount
                    * greatest(toFloat64(line_amount_excluding_tax), toFloat64(amount), 0.0)
                    / toFloat64(invoice_positive_recurring_amount)
                )),
                toInt64(0)
            )
        )
    ) as mrr_discount_amount,
    is_proration,
    line_recurring_interval,
    line_recurring_interval_count,
    period_start,
    period_end,
    invoice_period_start,
    invoice_period_end,
    invoice_status,
    billing_reason,
    currency,
    invoice_created_ts,
    invoice_amount_paid,
    line_amount_excluding_tax,
    toUInt32(if(
        source_line_order > 0,
        source_line_order,
        row_number() over (
            partition by source_id, invoice_id
            order by line_id
        )
    )) as line_order,
    source_line_order,
    is_full_line_source,
    line_json
from discount_context
where line_id != ''
