-- Base-event invariant: every subscription-level 'churn' event emitted by a
-- Stripe-native subscription
-- must be attributed to the month of the FIRST MISSED BILLING — i.e.
-- toStartOfMonth(latest_paid_cycle.period_end + 1 interval). This mirrors
-- ChartMogul's convention and aligns `ends`, `inferred_ends`, and
-- `customer_churns` on a single timing semantic.
--
-- Scope:
--   - Stripe-native subs only (manual virtual subs use manual_ends with
--     addDays(period_end, interval) as event_ts — a different convention
--     because there is no cycle-invoice concept for manual items).
--   - Excludes non-recurring proration gap churns. Those are ChartMogul-style
--     intra-cycle activity rows where a paired proration line explicitly
--     drains an item to $0 before reactivation; they are not missed-billing
--     churns and intentionally fire at the proration line's period_start.
--   - Reason filter = 'churn' in subscription_mrr_base_events. The final
--     subscription_mrr_events model relabels at customer level for
--     ChartMogul parity, so final churn rows can also arise from
--     customer-level balance transitions.
--
-- Why period_end + 1 interval (not period_end itself): churn belongs
-- to the month of the next expected cycle, not the month of the last paid
-- cycle. A sub whose last paid cycle ends on Jan 3 churns in February
-- (next cycle = Feb 3), not in January.
--
-- Ordering key (`argMax(period_end, greatest(period_start, coalesce(
-- created_ts, paid_at)))`) mirrors the model's `latest_cycle` CTE
-- exactly so the test doesn't flag the model as violating an invariant
-- of its own construction when a sub has two invoices with identical
-- period_start (subscription_create + first subscription_cycle).
with paid_cycle_subscription_ids as (
    select distinct source_id, subscription_id
    from {{ ref('stg_stripe__invoices') }} i
    where status = 'paid'
      and subscription_id != ''
      and billing_reason in ('subscription_cycle', 'subscription_create')
      and total > 0
),
paid_update_state_invoice_ids as (
    select
        il.source_id,
        il.invoice_id
    from {{ ref('stg_stripe__invoice_lines') }} il
    left join paid_cycle_subscription_ids pc
        on il.source_id = pc.source_id
       and il.subscription_id = pc.subscription_id
    where il.invoice_status = 'paid'
      and il.invoice_amount_paid > 0
      and il.subscription_id != ''
      and il.billing_reason = 'subscription_update'
      and pc.subscription_id = ''
      and il.line_recurring_interval in ('day', 'week', 'month', 'year')
      and il.line_recurring_interval_count > 0
      and dateDiff('day', il.period_start, il.period_end) > 0
    group by il.source_id, il.invoice_id
    having countIf(il.is_proration = true and il.amount < 0) = 0
       and countIf(il.amount > 0 or il.line_unit_amount > 0) > 0
),
latest_paid_cycle as (
    select
        i.source_id,
        i.subscription_id,
        argMax(i.period_end, greatest(i.period_start, coalesce(i.created_ts, i.paid_at))) as period_end
    from {{ ref('stg_stripe__invoices') }} i
    left join paid_update_state_invoice_ids update_state
        on i.source_id = update_state.source_id
       and i.invoice_id = update_state.invoice_id
    where i.status = 'paid'
      and i.subscription_id != ''
      and (
          i.billing_reason in ('subscription_cycle', 'subscription_create')
          or update_state.invoice_id != ''
      )
    group by i.source_id, i.subscription_id
),
sub_interval as (
    select
        source_id,
        subscription_id,
        argMax(line_recurring_interval, invoice_created_ts)       as interval,
        argMax(line_recurring_interval_count, invoice_created_ts) as interval_count
    from {{ ref('stg_stripe__invoice_lines') }}
    where subscription_id != ''
      and line_recurring_interval != ''
      and line_recurring_interval_count > 0
    group by source_id, subscription_id
),
non_recurring_gap_churns as (
    select
        il.source_id,
        il.subscription_id,
        il.period_start as event_ts
    from {{ ref('stg_stripe__invoice_lines') }} il
    inner join (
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
    ) gap_pairs
      on il.source_id = gap_pairs.source_id
     and il.invoice_id = gap_pairs.invoice_id
     and il.subscription_id = gap_pairs.subscription_id
     and il.subscription_item_id = gap_pairs.subscription_item_id
    where il.amount < 0
)
select
    e.source_id,
    e.subscription_id,
    e.event_ts,
    lc.period_end,
    si.interval,
    si.interval_count,
    toStartOfMonth(e.event_ts) as event_month,
    toStartOfMonth(
        multiIf(
            si.interval = 'year',  addYears(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
            si.interval = 'week',  addWeeks(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
            si.interval = 'day',   addDays(lc.period_end,  toInt32(coalesce(si.interval_count, 1))),
            addMonths(lc.period_end, toInt32(coalesce(si.interval_count, 1)))
        )
    ) as expected_month
from {{ ref('subscription_mrr_base_events') }} e
inner join latest_paid_cycle lc
    on e.source_id = lc.source_id
   and e.subscription_id = lc.subscription_id
left join sub_interval si
    on e.source_id = si.source_id
   and e.subscription_id = si.subscription_id
where e.reason = 'churn'
  and e.subscription_id not like 'manual:%'
  and (e.source_id, e.subscription_id, e.event_ts) not in (
      select source_id, subscription_id, event_ts
      from non_recurring_gap_churns
  )
  and toStartOfMonth(e.event_ts) != toStartOfMonth(
        multiIf(
            si.interval = 'year',  addYears(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
            si.interval = 'week',  addWeeks(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
            si.interval = 'day',   addDays(lc.period_end,  toInt32(coalesce(si.interval_count, 1))),
            addMonths(lc.period_end, toInt32(coalesce(si.interval_count, 1)))
        )
    )
