{% if var('enable_pair_fire_cycles', false) %}
-- When pair-fire is on, the NET of expansion+contraction at a single
-- event_ts per sub must equal the cycle-to-cycle monthly_mrr delta.
-- The expected net is computed inline from stg_stripe__invoices by re-
-- deriving paid_cycles; we don't reference an intermediate CTE because
-- paid_cycles_with_prev lives inside subscription_mrr_events.sql and
-- isn't exposed as a dbt ref.
--
-- ClickHouse 24.10 workaround: the engine cannot resolve identifiers from
-- the outer scope when a JOIN side contains a subquery with window functions
-- ("Resolve identifier from parent scope only supported for constants and
-- CTE"). Fix: wrap the window-function subquery in an extra select layer
-- so ClickHouse sees a plain column reference at the JOIN boundary.
-- Mirrors the customer_churns inlining pattern in subscription_mrr_events.
select
    e.source_id,
    e.subscription_id,
    toString(e.event_ts) as event_ts,
    pr.exp_cents,
    pr.con_cents,
    e.expected_net
from (
    -- Extra wrapper required: ClickHouse 24.10 fails to resolve column
    -- identifiers from a JOIN when the subquery contains window functions
    -- unless it is wrapped in an additional SELECT layer.
    select source_id, subscription_id, event_ts, expected_net
    from (
        select
            source_id, subscription_id, event_ts,
            toInt64(monthly_mrr - prev_monthly_mrr) as expected_net
        from (
            select
                source_id, subscription_id, event_ts, monthly_mrr,
                lagInFrame(monthly_mrr) over (
                    partition by source_id, subscription_id order by event_ts
                ) as prev_monthly_mrr,
                row_number() over (
                    partition by source_id, subscription_id order by event_ts
                ) as paid_rn
            from (
                select
                    i.source_id                                 as source_id,
                    i.subscription_id                           as subscription_id,
                    assumeNotNull(greatest(
                        i.period_start, coalesce(i.created_ts, i.paid_at)
                    ))                                          as event_ts,
                    {{ invoice_monthly_mrr('i', 's') }}         as monthly_mrr
                from {{ ref('stg_stripe__invoices') }} i
                inner join {{ ref('stg_stripe__subscriptions') }} s
                    on i.source_id = s.source_id and i.subscription_id = s.subscription_id
                left join {{ ref('stg_stripe__invoice_plan_rates') }} il_rates
                    on i.source_id = il_rates.source_id and i.invoice_id = il_rates.invoice_id
                where i.status = 'paid'
                  and i.subscription_id != ''
                  and i.billing_reason in ('subscription_cycle', 'subscription_create')
                  and s.current_period_end > s.current_period_start
            ) base
            where monthly_mrr > 0
        ) windowed
        where paid_rn > 1 and monthly_mrr != prev_monthly_mrr
    ) filtered
) e
inner join (
    select
        source_id, subscription_id, event_ts,
        sum(if(reason = 'expansion', mrr_delta, 0))  as exp_cents,
        sum(if(reason = 'contraction', mrr_delta, 0)) as con_cents,
        count(*) as pair_count
    from {{ ref('subscription_mrr_events') }}
    where reason in ('expansion', 'contraction')
    group by source_id, subscription_id, event_ts
    having pair_count = 2
) pr
    on e.source_id = pr.source_id
   and e.subscription_id = pr.subscription_id
   and e.event_ts = pr.event_ts
where abs((pr.exp_cents + pr.con_cents) - e.expected_net) > 1
{% else %}
-- Inert when pair-fire is off.
select 1 where 1 = 0
{% endif %}
