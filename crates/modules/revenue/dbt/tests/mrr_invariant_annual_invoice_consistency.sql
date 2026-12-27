-- For every active sub, check that subscription_mrr.mrr is consistent with
-- the latest paid cycle invoice's amount under the expected arithmetic:
--   amount == mrr * months_in_period
--
-- Two regimes — both must hold within a 2¢ rounding tolerance:
--   1. Full-cycle invoice (inv_period_days >= 28):
--        invoice_amount == mrr * round(inv_days / 30.44)
--      Fails Bug #1 (short-period yearly inflation) loudly because those
--      produced amount == mrr (implicit months=1) even though the sub's
--      real billing interval was 12.
--   2. Short-period invoice (inv_period_days < 28) with sub_days > inv_days*2:
--        invoice_amount ~= mrr * round(sub_days / 30.44)
--      Enforces the fallback to subscription period for truncated cycles.
--
-- Virtual subs created from manual invoices (subscription_id LIKE 'manual:%')
-- are excluded; they are tested by manual_chain_coverage.
with latest_cycle as (
    select
        i.source_id,
        i.subscription_id,
        {% if var('mrr_amount_source') == 'total_excluding_tax' %}
        i.total_excluding_tax
        {% elif var('mrr_amount_source') == 'net_price' %}
        greatest(i.total_excluding_tax, i.total)
        {% else %}
        i.subtotal_excluding_tax
        {% endif %}                                         as invoice_amount,
        dateDiff('day', i.period_start, i.period_end)       as inv_days,
        dateDiff('day', s.current_period_start, s.current_period_end) as sub_days,
        row_number() over (
            partition by i.source_id, i.subscription_id
            order by coalesce(i.paid_at, i.created_ts) desc
        )                                                   as rn
    from {{ ref('stg_stripe__invoices') }} i
    inner join {{ ref('stg_stripe__subscriptions') }} s
        on i.source_id = s.source_id and i.subscription_id = s.subscription_id
    where i.status = 'paid'
      and i.subscription_id != ''
      and i.subscription_id not like 'manual:%'
      and i.billing_reason = 'subscription_cycle'
      and s.current_period_end > s.current_period_start
),

latest_cycle_filtered as (
    select *
    from latest_cycle
    where rn = 1
      and invoice_amount > 0
),

expected as (
    select
        source_id,
        subscription_id,
        invoice_amount,
        inv_days,
        sub_days,
        -- Expected months from invoice period when its own rounding is >=1
        -- AND the subscription period is NOT much longer (fallback rule).
        case
            when inv_days >= 28 and sub_days <= inv_days * 2
                then toInt64(round(inv_days / 30.44))
            else toInt64(greatest(round(sub_days / 30.44), 1))
        end                                                 as expected_months
    from latest_cycle_filtered
)

select
    sm.source_id,
    sm.subscription_id,
    sm.mrr,
    e.invoice_amount,
    e.inv_days,
    e.sub_days,
    e.expected_months,
    (sm.mrr * e.expected_months)                           as implied_amount,
    abs(sm.mrr * e.expected_months - e.invoice_amount)     as abs_drift_cents
from {{ ref('subscription_mrr') }} sm
inner join expected e
    on sm.source_id = e.source_id and sm.subscription_id = e.subscription_id
where sm.status in ('active', 'trialing', 'past_due')
  and sm.mrr > 0
  and e.expected_months > 0
  -- Tolerance: 2¢ per month of the expected interval. mrr is stored as an
  -- integer cent value, so multiplying by e.expected_months propagates up
  -- to e.expected_months cents of rounding drift. 2¢ × months gives a
  -- comfortable margin without hiding real regressions.
  and abs(sm.mrr * e.expected_months - e.invoice_amount) > greatest(e.expected_months * 2, 2)
  -- Under plan_rate mode the invariant mrr × months == invoice_amount does not
  -- hold (plan_rate ignores discounts and proration). Disable the test entirely.
  {% if var('mrr_amount_source') == 'plan_rate' %}
  and 1 = 0
  {% endif %}
