{{
    config(
        order_by='(source_id, invoice_id, subscription_item_id)'
    )
}}

-- Per (invoice, subscription_item_id) final state and per-item monthly
-- MRR. The selected line's net economic amount drives MRR, not just
-- quantity × unit_amount. This matters for:
--   * line-level discounts where invoice subtotal already equals net total,
--   * tiered/custom recurring prices where line_unit_amount = 0 and the
--     revenue sits on line.amount,
--   * update-only annual invoices that ChartMogul treats as active MRR.
--
-- Final-state selection rule:
-- argMax(x, (line_order, line_id)) over non-proration + positive-amount proration
-- lines that either have recurring unit pricing or a positive recurring
-- line amount.
--
-- Aliases use `final_` prefix to dodge ClickHouse 24.10's argMax(x,
-- line_id) AS x identifier-resolution bug. Output column
-- `item_monthly_mrr_cents` is the per-item net MRR after MRR-applicable
-- discounts; the same scaling formula as stg_stripe__invoice_plan_rates
-- (unit × qty / months).

with final_state_per_item as (
    -- Lines with subscription_item_id: keep the latest state-declaring
    -- line per item via argMax by source line order.
    select
        source_id,
        invoice_id,
        subscription_item_id,
        argMax(line_unit_amount,              (line_order, line_id)) as final_unit_amount,
        argMax(quantity,                      (line_order, line_id)) as final_quantity,
        argMax(line_recurring_interval,       (line_order, line_id)) as final_interval,
        argMax(line_recurring_interval_count, (line_order, line_id)) as final_interval_count,
        argMax(amount,                        (line_order, line_id)) as final_amount,
        argMax(discount_amount,               (line_order, line_id)) as final_discount_amount,
        argMax(mrr_discount_amount,           (line_order, line_id)) as final_mrr_discount_amount,
        argMax(period_start,                  (line_order, line_id)) as final_period_start,
        argMax(period_end,                    (line_order, line_id)) as final_period_end,
        argMax(is_proration,                  (line_order, line_id)) as final_is_proration
    from {{ ref('stg_stripe__invoice_lines') }}
    where line_recurring_interval in ('day', 'week', 'month', 'year')
      and subscription_item_id != ''
      and (line_unit_amount > 0 or amount > 0)
      and (is_proration = false or amount > 0)
    group by source_id, invoice_id, subscription_item_id

    union all

    -- Lines without subscription_item_id (rare): each contributes
    -- individually with its own quantity. Key on line_id as a synthetic
    -- "item" so the output is still unique per (invoice, item).
    select
        source_id,
        invoice_id,
        line_id                           as subscription_item_id,
        line_unit_amount                  as final_unit_amount,
        quantity                          as final_quantity,
        line_recurring_interval           as final_interval,
        line_recurring_interval_count     as final_interval_count,
        amount                            as final_amount,
        discount_amount                   as final_discount_amount,
        mrr_discount_amount               as final_mrr_discount_amount,
        period_start                      as final_period_start,
        period_end                        as final_period_end,
        is_proration                      as final_is_proration
    from {{ ref('stg_stripe__invoice_lines') }}
    where line_recurring_interval in ('day', 'week', 'month', 'year')
      and subscription_item_id = ''
      and (line_unit_amount > 0 or amount > 0)
      and (is_proration = false or amount > 0)
)

select
    source_id,
    invoice_id,
    subscription_item_id,
    final_unit_amount,
    final_quantity,
    final_interval,
    final_interval_count,
    final_amount,
    final_discount_amount,
    final_mrr_discount_amount,
    final_period_start,
    final_period_end,
    final_is_proration,
    toInt64(round(
        if(
            final_is_proration = true
            and final_unit_amount > 0
            and final_quantity > 0,
            toFloat64(final_quantity) * final_unit_amount
            / greatest(multiIf(
                final_interval = 'day',   final_interval_count / 30.44,
                final_interval = 'week',  final_interval_count / 4.3452,
                final_interval = 'month', toFloat64(final_interval_count),
                final_interval = 'year',  toFloat64(final_interval_count) * 12,
                1.0
            ), 1.0)
            * if(
                abs(toFloat64(final_amount)) > 0,
                toFloat64(greatest(
                    toInt64(abs(final_amount)) - toInt64(final_mrr_discount_amount),
                    toInt64(0)
                )) / abs(toFloat64(final_amount)),
                1.0
            ),
        if(
            greatest(final_amount - final_mrr_discount_amount, 0) > 0
            and dateDiff('day', final_period_start, final_period_end) > 0,
            toFloat64(greatest(final_amount - final_mrr_discount_amount, 0))
            / greatest(round(dateDiff('day', final_period_start, final_period_end) / 30.44), 1),
            toFloat64(final_quantity) * final_unit_amount
            / greatest(multiIf(
                final_interval = 'day',   final_interval_count / 30.44,
                final_interval = 'week',  final_interval_count / 4.3452,
                final_interval = 'month', toFloat64(final_interval_count),
                final_interval = 'year',  toFloat64(final_interval_count) * 12,
                1.0
            ), 1.0)
        ))
    )) as item_monthly_mrr_cents
from final_state_per_item
