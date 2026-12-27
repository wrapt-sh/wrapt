-- Fallback-completeness invariant: every currently-active subscription
-- whose latest paid recurring invoice had a nonzero amount (under the
-- var-configured field) MUST have at least one positive mrr_delta event.
-- A violation means the amount fallback chain in stg_stripe__invoices
-- returned 0 for that sub, or the event stream's monthly_mrr=0 filter
-- dropped the event. This is the only invariant guarding the plan's
-- core claim that "fallback covers every paid sub."
--
-- Internal-customer exclusion (Phase 5): subscription_mrr_events filters
-- out customers matching `excluded_email_patterns`. We apply the same
-- filter to `active_with_paid_invoice` so the invariant compares apples
-- to apples — otherwise every internal sub with a paid invoice shows as
-- a false-positive violation.
with
excluded_customers as (
    {{ excluded_customers() }}
),
active_with_paid_invoice as (
    select distinct
        i.source_id,
        i.subscription_id
    from {{ ref('stg_stripe__invoices') }} i
    inner join {{ ref('subscription_mrr') }} m
        on i.source_id = m.source_id and i.subscription_id = m.subscription_id
    where m.status in ('active', 'trialing', 'past_due')
      and i.status = 'paid'
      and i.billing_reason in ('subscription_cycle', 'subscription_create')
      and
        {% if var('mrr_amount_source') == 'total_excluding_tax' %}
        i.total_excluding_tax > 0
        {% elif var('mrr_amount_source') in ('net_price', 'plan_rate') %}
        -- plan_rate falls back to net_price for tiered-pricing invoices (unit_amount = 0),
        -- so both modes share the same "has MRR" predicate.
        greatest(i.total_excluding_tax, i.total) > 0
        {% else %}
        i.subtotal_excluding_tax > 0
        {% endif %}
      and (i.source_id, i.customer_id) not in (
          select source_id, customer_id from excluded_customers
      )
),
subs_with_positive_event as (
    select distinct source_id, subscription_id
    from {{ ref('subscription_mrr_events') }}
    where mrr_delta > 0
)
select a.source_id, a.subscription_id
from active_with_paid_invoice a
left join subs_with_positive_event p
    on a.source_id = p.source_id and a.subscription_id = p.subscription_id
where p.subscription_id is null or p.subscription_id = ''
