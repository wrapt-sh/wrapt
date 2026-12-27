-- Sanity: fewer than 5% of active subs should have mrr = 0 WHILE also
-- having at least one paid invoice with the var-configured amount > 0.
-- The "has_paid_nonzero" criterion must track the MRR derivation's
-- amount source — otherwise active subs with missing total_excluding_tax
-- but populated subtotal would be asymmetrically counted as "leaked".
with active_zero_mrr as (
    select source_id, subscription_id
    from {{ ref('subscription_mrr') }}
    where status in ('active', 'trialing', 'past_due')
      and mrr = 0
),
has_paid_nonzero as (
    select distinct source_id, subscription_id
    from {{ ref('stg_stripe__invoices') }}
    where status = 'paid'
      and
        {% if var('mrr_amount_source') == 'total_excluding_tax' %}
        total_excluding_tax > 0
        {% elif var('mrr_amount_source') in ('net_price', 'plan_rate') %}
        -- plan_rate falls back to net_price for tiered-pricing invoices (unit_amount = 0),
        -- so both modes share the same "has MRR" predicate.
        greatest(total_excluding_tax, total) > 0
        {% else %}
        subtotal_excluding_tax > 0
        {% endif %}
),
leak as (
    select z.source_id, count() as leaked
    from active_zero_mrr z
    inner join has_paid_nonzero h
        on z.source_id = h.source_id and z.subscription_id = h.subscription_id
    group by z.source_id
),
totals as (
    select source_id, count() as active_total
    from {{ ref('subscription_mrr') }}
    where status in ('active', 'trialing', 'past_due')
    group by source_id
)
select t.source_id, t.active_total, coalesce(l.leaked, 0) as leaked
from totals t
left join leak l on t.source_id = l.source_id
where t.active_total >= 20
  and coalesce(l.leaked, 0) > t.active_total * 0.05
