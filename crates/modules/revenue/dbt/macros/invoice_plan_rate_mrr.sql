{# Per-invoice monthly MRR computed from selected invoice-line item states.
   stg_stripe__invoice_plan_rates already stores net monthly MRR per invoice:
   line.amount - line.discount_amount normalized by the line coverage period,
   with a unit × quantity fallback only when the selected line has no amount.

   REQUIRES the calling model to LEFT JOIN stg_stripe__invoice_plan_rates as
   il_rates on (source_id, invoice_id) before invoking this macro, e.g.:

     left join {{ ref('stg_stripe__invoice_plan_rates') }} il_rates
         on i.source_id = il_rates.source_id
        and i.invoice_id = il_rates.invoice_id

   ClickHouse 24.10 does not support correlated scalar subqueries with outer
   column references, so line-level aggregation is pre-materialized in
   stg_stripe__invoice_plan_rates rather than computed inline.

   Formula (primary path, when il_rates.plan_rate_cents > 0):
     monthly_mrr = sum(selected line net monthly MRR)

   Fallback (when plan_rate_cents = 0 or NULL — tiered/volume pricing):
     Some tenants use Stripe tiered/volume pricing where line.price.unit_amount
     is zero at the price level and the actual charge sits in line.amount.
     For invoices where ALL recurring lines have unit_amount = 0, il_rates
     returns NULL (no matching rows) or plan_rate_cents = 0. Fall back to the
     net_price formula (greatest(total_excluding_tax, total) normalized by
     invoice or subscription period — same as mrr_amount_source='net_price').

   Arguments:
     invoice_alias: alias for stg_stripe__invoices (e.g. 'i')
     sub_alias:     alias for stg_stripe__subscriptions (e.g. 's')
     il_rates_alias: alias for stg_stripe__invoice_plan_rates LEFT JOIN
                     (default: 'il_rates')
#}
{% macro invoice_plan_rate_mrr(invoice_alias, sub_alias, il_rates_alias='il_rates') %}
if(
    {{ invoice_alias }}.total > 0,
    -- Invoice has revenue: use pre-aggregated net plan-rate MRR (or net_price fallback).
    coalesce(
        nullIf(
            toInt64(round(coalesce({{ il_rates_alias }}.plan_rate_cents, 0))),
            0
        ),
        -- Fallback: net_price formula for tiered-pricing invoices
        -- (all recurring lines have unit_amount = 0 → plan_rate_cents = 0 or NULL).
        toInt64(round(
            greatest({{ invoice_alias }}.total_excluding_tax, {{ invoice_alias }}.total)
            / greatest(
                round(
                    if(
                        round(dateDiff('day', {{ invoice_alias }}.period_start, {{ invoice_alias }}.period_end) / 30.44) >= 1
                        and dateDiff('day', {{ sub_alias }}.current_period_start, {{ sub_alias }}.current_period_end)
                            <= dateDiff('day', {{ invoice_alias }}.period_start, {{ invoice_alias }}.period_end) * 2,
                        dateDiff('day', {{ invoice_alias }}.period_start, {{ invoice_alias }}.period_end),
                        dateDiff('day', {{ sub_alias }}.current_period_start, {{ sub_alias }}.current_period_end)
                    )
                    / 30.44
                ),
                1
            )
        ))
    ),
    -- $0-total invoice: no revenue changed hands — never anchor an MRR start event.
    0
)
{% endmacro %}
