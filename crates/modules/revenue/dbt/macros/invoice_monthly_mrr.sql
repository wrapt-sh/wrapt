{# Per-invoice normalized monthly MRR.
   Arguments:
     invoice_alias: alias for stg_stripe__invoices (e.g. 'i')
     sub_alias:     alias for stg_stripe__subscriptions (e.g. 's')
   Dispatches on var('mrr_amount_source'):
     - 'plan_rate'              → from invoice line payload, discount-adjusted
                                  (new default once Task 8 flips it)
     - 'net_price'              → post-discount amount / period
     - 'total_excluding_tax'    → post-discount without fallback
     - 'subtotal_excluding_tax' → pre-discount list-price (historical default)
   Plan_rate returns monthly MRR directly; the other three modes divide an
   invoice amount by a period divisor (invoice or subscription period).
#}
{% macro invoice_monthly_mrr(invoice_alias, sub_alias) %}
{% if var('mrr_amount_source') == 'plan_rate' %}
{{ invoice_plan_rate_mrr(invoice_alias, sub_alias) }}
{% else %}
toInt64(round(
    {% if var('mrr_amount_source') == 'total_excluding_tax' %}
    {{ invoice_alias }}.total_excluding_tax
    {% elif var('mrr_amount_source') == 'net_price' %}
    greatest({{ invoice_alias }}.total_excluding_tax, {{ invoice_alias }}.total)
    {% else %}
    {{ invoice_alias }}.subtotal_excluding_tax
    {% endif %}
    / greatest(
        round(
            {% if var('mrr_period_source', 'invoice_with_fallback') == 'subscription' %}
            dateDiff('day', {{ sub_alias }}.current_period_start, {{ sub_alias }}.current_period_end)
            {% else %}
            if(
                round(dateDiff('day', {{ invoice_alias }}.period_start, {{ invoice_alias }}.period_end) / 30.44) >= 1
                and dateDiff('day', {{ sub_alias }}.current_period_start, {{ sub_alias }}.current_period_end)
                    <= dateDiff('day', {{ invoice_alias }}.period_start, {{ invoice_alias }}.period_end) * 2,
                dateDiff('day', {{ invoice_alias }}.period_start, {{ invoice_alias }}.period_end),
                dateDiff('day', {{ sub_alias }}.current_period_start, {{ sub_alias }}.current_period_end)
            )
            {% endif %}
            / 30.44
        ),
        1
    )
))
{% endif %}
{% endmacro %}
