{{
    config(
        order_by='(source_id, subscription_id, event_ts)',
        query_settings={
            'query_plan_max_optimizations_to_apply': 50000,
            'join_algorithm': 'hash',
        }
    )
}}

-- ClickHouse 24.10's default max_query_plan_optimizations_to_apply (10000)
-- is tight for this model (~20 CTEs + Phase 5B jinja branches). Bumped
-- above so the planner does not trip on complex cycle-to-cycle paths.
--
-- ClickHouse 26.8: the default join_algorithm ('direct,parallel_hash,hash') sizes
-- hash tables per bucket, and with the ~40 joins here (CTEs are inlined at every
-- use) a 150-subscription seed needed more than 12 GiB; 'hash' needs about 0.2 GiB.


-- Base MRR-change events per subscription, replayable chronologically.
-- Final ChartMogul-style customer-level labels are applied in
-- subscription_mrr_events; this base model intentionally remains
-- subscription-scoped.
--
-- Base event types:
--   'new'          first paid recurring invoice for a customer with no prior
--                  churn (or whose prior churn was >30 days ago): +monthly_mrr
--   'reactivation' first paid recurring invoice for a customer whose most
--                  recent prior churn was within 30 days: +monthly_mrr
--                  (delta amount identical to 'new'; only the label differs)
--   'expansion'    subsequent cycle invoice with higher monthly amount, OR a
--                  subscription_update proration with positive net amount
--   'contraction'  subsequent cycle invoice with lower monthly amount, OR a
--                  subscription_update proration with negative net amount
--   'churn'        subscription's canceled_at: -(last cycle monthly +
--                  updates after last cycle)
--
-- Invariant: sum(mrr_delta) per active sub == subscription_mrr.mrr.
-- Invariant: sum(mrr_delta) per canceled sub == 0.
-- Invariant: subscription start reactivations in this base stream are
--   preceded by a churn for the same (tenant, customer) within the 30 days
--   prior. The final wrapper also labels customer-level returns from zero as
--   reactivation, even after longer inactive gaps.
--
-- Phase 3 addition: subscription_update invoices carry mid-cycle proration
-- lines (old-price negative + new-price positive). We decompose each into
-- a single monthly_mrr delta emitted at the invoice's created_ts. To keep
-- the running-sum invariant intact, the NEXT cycle's `changes` delta
-- subtracts the sum of updates in its window; the churn delta similarly
-- subtracts updates after the latest cycle invoice.

with paid_cycle_subscription_ids as (
    select distinct source_id, subscription_id
    from {{ ref('stg_stripe__invoices') }}
    where status = 'paid'
      and subscription_id != ''
      and billing_reason in ('subscription_cycle', 'subscription_create')
      and total > 0
),

-- Paid subscription_update invoices can be the first real paid MRR state
-- for annual/tiered subscriptions. Stripe later voids the scheduled cycle,
-- so requiring a paid cycle anchor drops the customer from MRR entirely.
-- Keep only non-proration state invoices for subscriptions with no paid
-- cycle/create revenue, so regular mid-cycle proration invoices continue
-- through the proration event path.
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

recurring_invoices as (
    select
        i.source_id                                 as source_id,
        i.subscription_id                           as subscription_id,
        i.invoice_id                                as invoice_id,
        i.customer_id                               as customer_id,
        -- Attribute events by invoice creation time, not payment time. Stripe
        -- creates cycle invoices at period_end (within seconds) and retries
        -- payment over days if the first charge fails; attributing by paid_at
        -- drifts late-paid cycles into the following month while ChartMogul
        -- attributes by coverage period. As for manual
        -- invoices, greatest(period_start, created_ts) keeps
        -- the event inside the coverage period for backdated/manual anomalies
        -- where created_ts somehow precedes period_start.
        assumeNotNull(greatest(
            i.period_start,
            coalesce(i.created_ts, i.paid_at)
        ))                                          as event_ts,
        i.period_end                                as period_end,
        {{ invoice_monthly_mrr('i', 's') }}         as monthly_mrr,
        if(
            i.subtotal_excluding_tax > 0,
            toFloat64(
                if(
                    i.total_excluding_tax > 0,
                    toInt64(i.total_excluding_tax),
                    toInt64(i.total)
                )
            ) / i.subtotal_excluding_tax,
            1.0
        )                                           as invoice_discount_ratio,
        row_number() over (
            partition by i.source_id, i.subscription_id
            order by greatest(i.period_start, coalesce(i.created_ts, i.paid_at))
        )                                           as rn,
        lagInFrame({{ invoice_monthly_mrr('i', 's') }}) over (
            partition by i.source_id, i.subscription_id
            order by greatest(i.period_start, coalesce(i.created_ts, i.paid_at))
        )                                           as prev_monthly_mrr,
        lagInFrame(assumeNotNull(greatest(i.period_start, coalesce(i.created_ts, i.paid_at)))) over (
            partition by i.source_id, i.subscription_id
            order by greatest(i.period_start, coalesce(i.created_ts, i.paid_at))
        )                                           as prev_event_ts,
        row_number() over (
            partition by i.source_id, i.subscription_id
            order by greatest(i.period_start, coalesce(i.created_ts, i.paid_at)) desc
        )                                           as rn_desc
    from {{ ref('stg_stripe__invoices') }} i
    inner join {{ ref('stg_stripe__subscriptions') }} s
        on i.source_id = s.source_id and i.subscription_id = s.subscription_id
    left join {{ ref('stg_stripe__invoice_plan_rates') }} il_rates
        on i.source_id = il_rates.source_id and i.invoice_id = il_rates.invoice_id
    left join paid_update_state_invoice_ids update_state
        on i.source_id = update_state.source_id
       and i.invoice_id = update_state.invoice_id
    where i.subscription_id != ''
      and (
          (
              i.billing_reason in ('subscription_cycle', 'subscription_create')
              and i.status = 'paid'
          )
          or update_state.invoice_id != ''
      )
      -- Stripe emits $0 cycle invoices when an annual subscription is canceled
      -- or reissued mid-period. If that invoice ends before the subscription's
      -- paid-through current_period_end, ChartMogul keeps the prior MRR state
      -- instead of draining MRR immediately from the zero-dollar settlement.
      and not (
          i.billing_reason = 'subscription_cycle'
          and i.status = 'paid'
          and i.total = 0
          and i.period_end < s.current_period_end
      )
      and s.current_period_end > s.current_period_start
),

-- Subset of recurring_invoices restricted to cycles with non-zero MRR.
-- $0 trial subscription_create rows are kept in recurring_invoices so
-- `changes` can still emit the cycle-to-$0 contraction that drains the
-- running sum when Stripe issues a final $0 cycle after cancel, AND so
-- `latest_cycle` / `ends` see that $0 cycle for churn-gate bookkeeping.
-- paid_cycles is the anchor for start events: anchoring `starts_raw` on
-- paid_rn=1 (not recurring_invoices.rn=1) ensures a trial-converted sub
-- emits `new` at its first real paid cycle rather than misfiring `rn=2`
-- as `changes` expansion against a $0 trial baseline.
paid_cycles as (
    select
        source_id,
        subscription_id,
        customer_id,
        event_ts,
        monthly_mrr,
        row_number() over (
            partition by source_id, subscription_id
            order by event_ts
        )                                            as paid_rn,
        row_number() over (
            partition by source_id, subscription_id
            order by event_ts desc
        )                                            as paid_rn_desc
    from recurring_invoices
    where monthly_mrr > 0
),

-- First paid cycle per sub. An update before this represents a trial-time
-- plan change (no paid baseline) and would leave the invariant unbalanced
-- since no start/churn event counter-balances it.
first_cycles as (
    select
        source_id,
        subscription_id,
        event_ts                                     as first_cycle_ts
    from paid_cycles
    where paid_rn = 1
),

    -- Proration invoice selector. Subscription_update invoices keep the legacy
    -- amount-normalized decomposition. Subscription_cycle invoices are handled
    -- separately below as item state transitions; summing their prorated line
    -- amounts can overdraw running MRR between transitions.
    proration_invoices as (
        select source_id, invoice_id
        from {{ ref('stg_stripe__invoice_lines') }}
        where invoice_status = 'paid'
          and ((billing_reason = 'subscription_update')
               or (billing_reason = 'subscription_cycle' and is_proration = true))
        group by source_id, invoice_id
        having min(amount) < 0
    ),

{% if var('decompose_cycle_prorations', false) %}
-- Phase 5B: for annual subscriptions with mid-year changes, Stripe re-
-- represents those changes as proration lines on the subsequent cycle
-- invoice. If we fire events from BOTH the original subscription_update
-- invoice AND the later cycle invoice at the same (sub, period_start),
-- we double-count. Dedup by DATE (not DateTime): the cycle-invoice
-- true-up uses a slightly later timestamp than the original update's
-- prorations (Stripe re-stamps when it reconciles) so exact-equality
-- misses the match. Date granularity is close enough — two legit mid-
-- cycle changes on the same day on the same sub are rare and
-- independently verifiable.
covered_update_period_starts as (
    select distinct
        il.source_id, il.subscription_id, toDate(il.period_start) as period_date
    from {{ ref('stg_stripe__invoice_lines') }} il
    inner join proration_invoices pi
        on il.source_id = pi.source_id
       and il.invoice_id = pi.invoice_id
    where il.billing_reason = 'subscription_update'
      and il.is_proration = true
      and il.invoice_status = 'paid'
      and il.subscription_id != ''
),
{% endif %}

    -- Legacy subscription_update decomposition: use Stripe's prorated amounts,
    -- normalized to monthly. This path intentionally does not include
    -- subscription_cycle lines; cycle-invoice prorations are reconstructed from
    -- item state transitions below.
    subscription_update_prorations as (
        select
            il.source_id                                 as source_id,
            il.subscription_id                           as subscription_id,
            il.customer_id                               as customer_id,
            il.invoice_created_ts                        as event_ts,
            toInt64(round(sum(
                toFloat64(il.amount) * 30.44
                / greatest(dateDiff('day', il.period_start, il.period_end), 1)
            )))                                         as mrr_delta,
            0                                           as is_non_recurring_gap_event
    from {{ ref('stg_stripe__invoice_lines') }} il
    inner join {{ ref('stg_stripe__subscriptions') }} s
        on il.source_id = s.source_id
       and il.subscription_id = s.subscription_id
    -- Require the sub to have at least one paid cycle, else the update is
    -- trial-only notional and no offsetting start/churn event exists.
    inner join first_cycles fc
        on il.source_id = fc.source_id
       and il.subscription_id = fc.subscription_id
    inner join proration_invoices pi
        on il.source_id = pi.source_id
       and il.invoice_id = pi.invoice_id
        where il.invoice_status = 'paid'
          and il.invoice_amount_paid > 0  -- skip notional trial-time & credit invoices
          and il.subscription_id != ''
          and dateDiff('day', il.period_start, il.period_end) > 0
          and il.billing_reason = 'subscription_update'
        group by
            il.source_id,
            il.subscription_id,
            il.customer_id,
            il.invoice_created_ts
        having mrr_delta != 0
    ),

    {% if var('decompose_cycle_prorations', false) %}
    -- Cycle-invoice proration decomposition from item states. Negative
    -- recurring proration lines declare the old item state; positive
    -- recurring proration lines declare the post-change item state. Deltas
    -- are computed against the previous state for the same subscription item,
    -- which preserves same-timestamp ChartMogul activities without overdrawing
    -- MRR across multiple same-day transitions.
    cycle_base_item_states as (
        select
            r.source_id                                   as source_id,
            r.subscription_id                             as subscription_id,
            r.customer_id                                 as customer_id,
            coalesce(
                nullIf(cm.canonical_subscription_item_id, ''),
                s.subscription_item_id
            )                                            as subscription_item_id,
            r.event_ts,
            ''                                           as line_id,
            toInt64(s.item_monthly_mrr_cents)            as item_mrr,
            0                                            as is_proration_state,
            0                                            as state_order,
            0                                            as is_non_recurring_gap_state
        from recurring_invoices r
        inner join {{ ref('stg_stripe__invoice_item_states') }} s
            on r.source_id = s.source_id
           and r.invoice_id = s.invoice_id
        left join {{ ref('subscription_mrr_item_canonical_map') }} cm
            on s.source_id = cm.source_id
           and r.subscription_id = cm.subscription_id
           and s.subscription_item_id = cm.subscription_item_id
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

    cycle_proration_item_states as (
        select
            il.source_id                                  as source_id,
            il.subscription_id                            as subscription_id,
            il.customer_id                                as customer_id,
            coalesce(
                nullIf(cm.canonical_subscription_item_id, ''),
                il.subscription_item_id
            )                                            as subscription_item_id,
            il.period_start                              as event_ts,
            il.line_id                                   as line_id,
            multiIf(
                nrp.subscription_item_id != '' and il.amount < 0,
                toInt64(0),
                nrp.subscription_item_id != '' and il.amount > 0,
                toInt64(round(
                    toFloat64(il.amount) * 30 * 24 * 3600
                    / greatest(dateDiff('second', il.period_start, il.period_end), 1)
                )),
                il.line_unit_amount > 0 and il.quantity > 0,
                toInt64(round(
                    toFloat64(il.quantity) * il.line_unit_amount
                    / greatest(multiIf(
                        il.line_recurring_interval = 'day',   il.line_recurring_interval_count / 30.44,
                        il.line_recurring_interval = 'week',  il.line_recurring_interval_count / 4.3452,
                        il.line_recurring_interval = 'month', toFloat64(il.line_recurring_interval_count),
                        il.line_recurring_interval = 'year',  toFloat64(il.line_recurring_interval_count) * 12,
                        1.0
                    ), 1.0) *
                    if(
                        abs(toFloat64(il.amount)) > 0,
                        toFloat64(greatest(
                            toInt64(abs(il.amount)) - toInt64(il.discount_amount),
                            toInt64(0)
                        )) / abs(toFloat64(il.amount)),
                        1.0
                    )
                )),
                toInt64(round(
                    toFloat64(greatest(
                        toInt64(abs(il.amount)) - toInt64(il.discount_amount),
                        toInt64(0)
                    )) * 30.44 * 24 * 3600
                    / greatest(dateDiff('second', il.period_start, il.period_end), 1)
                ))
            )                                            as item_mrr,
            1                                            as is_proration_state,
            if(il.amount < 0, 1, 2)                       as state_order,
            if(nrp.subscription_item_id != '', 1, 0)      as is_non_recurring_gap_state
        from {{ ref('stg_stripe__invoice_lines') }} il
        inner join {{ ref('stg_stripe__invoices') }} i
            on il.source_id = i.source_id
           and il.invoice_id = i.invoice_id
        inner join first_cycles fc
            on il.source_id = fc.source_id
           and il.subscription_id = fc.subscription_id
        inner join proration_invoices pi
            on il.source_id = pi.source_id
           and il.invoice_id = pi.invoice_id
        left join non_recurring_proration_pairs nrp
            on il.source_id = nrp.source_id
           and il.invoice_id = nrp.invoice_id
           and il.subscription_id = nrp.subscription_id
           and il.subscription_item_id = nrp.subscription_item_id
        left join {{ ref('subscription_mrr_item_canonical_map') }} cm
            on il.source_id = cm.source_id
           and il.subscription_id = cm.subscription_id
           and il.subscription_item_id = cm.subscription_item_id
        where il.invoice_status = 'paid'
          -- Credit-only Stripe updates have amount_paid = 0, but their
          -- proration lines still declare the post-update MRR state.
          -- ChartMogul counts those contractions, so state replay must too.
          and il.subscription_id != ''
          and il.subscription_item_id != ''
          and (
              il.is_proration = true
              or (
                  il.billing_reason = 'subscription_update'
                  and il.amount > 0
                  and il.line_recurring_interval in ('day', 'week', 'month', 'year')
                  and il.line_recurring_interval_count > 0
              )
          )
          and (
              (
                  il.amount != 0
                  and il.line_recurring_interval in ('day', 'week', 'month', 'year')
                  and il.line_recurring_interval_count > 0
                  and (il.line_unit_amount > 0 or il.amount > 0)
              )
              or nrp.subscription_item_id != ''
          )
          and il.period_start >= fc.first_cycle_ts
          and dateDiff('day', il.period_start, il.period_end) > 0
          and (
              il.billing_reason = 'subscription_update'
              or (
                  il.billing_reason = 'subscription_cycle'
                  and (il.source_id, il.subscription_id, toDate(il.period_start)) not in (
                      select source_id, subscription_id, period_date
                      from covered_update_period_starts
                  )
              )
          )
    ),

    cycle_item_state_stream as (
        select * from cycle_base_item_states
        union all
        select * from cycle_proration_item_states
    ),

    cycle_item_state_deltas as (
        select
            source_id,
            subscription_id,
            customer_id,
            event_ts,
            is_proration_state,
            state_order,
            is_non_recurring_gap_state,
            item_mrr - lagInFrame(item_mrr, 1, toInt64(0)) over (
                partition by source_id, subscription_id, subscription_item_id
                order by event_ts, is_proration_state, state_order, line_id
            )                                           as mrr_delta
        from cycle_item_state_stream
    ),

    cycle_proration_state_events as (
        select
            source_id,
            subscription_id,
            customer_id,
            event_ts,
            toInt64(mrr_delta)                          as mrr_delta,
            is_non_recurring_gap_state                  as is_non_recurring_gap_event
        from cycle_item_state_deltas
        where is_proration_state = 1
          and mrr_delta != 0
    ),
    {% endif %}

    update_prorations as (
        {% if var('decompose_cycle_prorations', false) %}
        select * from cycle_proration_state_events
        {% else %}
        select * from subscription_update_prorations
        {% endif %}
    ),

-- Sum of update-prorations that fired in (prev_cycle_ts, this_cycle_ts].
-- Applies to every cycle including rn=1 (where the window is from epoch
-- to the first cycle). Subtracted from both starts_raw and changes to
-- avoid double-counting against deltas already emitted at invoice time.
-- Note: ClickHouse 24.10 rejects non-equi join predicates, so the range
-- check lives inside the conditional sum instead of the ON clause.
--
-- Keyed on recurring_invoices.event_ts so that:
--   - starts_raw (sourced from paid_cycles.paid_rn=1) joining at the first
--     paid cycle's event_ts correctly gets updates from (prev rn, paid_rn=1 ts],
--     which captures mid-trial updates when rn=1 was a $0 trial.
--   - changes (sourced from recurring_invoices.rn>1) gets the usual
--     cycle-to-cycle window including Stripe's post-cancel $0 final cycle
--     so that cycle's contraction fires and drains the running sum.
updates_in_cycle as (
    select
        r.source_id                                  as source_id,
        r.subscription_id                            as subscription_id,
        r.event_ts                                   as cycle_ts,
        toInt64(coalesce(sum(if(
            up.event_ts > coalesce(r.prev_event_ts, toDateTime(0))
            and up.event_ts <= r.event_ts,
            up.mrr_delta,
            0
        )), 0))                                      as updates_in_window
    from recurring_invoices r
    left join update_prorations up
        on up.source_id = r.source_id
       and up.subscription_id = r.subscription_id
    group by r.source_id, r.subscription_id, r.event_ts
),

-- Latest cycle invoice per (tenant, sub) — broken out for the equi-only
-- updates-after join (ClickHouse 24.10 non-equi restriction). Uses the
-- absolute latest (not just paid): Stripe may issue a final $0 cycle
-- after cancel, and we want updates_after to be measured from there so
-- post-cancel updates (rare) don't leak into the churn delta.
latest_cycle as (
    select
        source_id,
        subscription_id,
        event_ts                                     as cycle_ts,
        period_end                                   as period_end,
        monthly_mrr
    from recurring_invoices
    where rn_desc = 1
),

-- Per-subscription billing interval, used to project the next expected
-- cycle from the latest paid period_end. ChartMogul attributes churn to
-- the month of the FIRST MISSED BILLING — for a canceled sub with last
-- paid cycle ending Nov 28 on a monthly plan, that's Dec 28 → Dec month;
-- for the same sub on an annual plan, that's Nov 28 2020 → Nov 2020.
-- The interval lives on invoice_lines (stripe_prices may miss many
-- prices, the same gap as in the plan_rate fallback). Take the
-- latest invoice-line's interval as authoritative, ignoring blank rows.
    subscription_intervals as (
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

    -- Sum of update-prorations that fired AFTER the latest cycle invoice.
    -- Used by `ends` so the churn delta zeroes out the running sum.
    updates_after_latest_cycle as (
        select
            up.source_id                                 as source_id,
            up.subscription_id                           as subscription_id,
            toInt64(sum(if(
                up.event_ts > lc.cycle_ts
                and (
                    not (
                        (
                            s.status = 'canceled'
                            and (s.canceled_at is not null or s.cancel_at is not null)
                            and toYear(coalesce(s.canceled_at, s.cancel_at)) >= 1971
                        )
                        or (
                            {{ var('use_inferred_churn', true) }}
                            and s.status != 'canceled'
                            and addDays(lc.period_end, {{ var('revenue_stopped_churn_days', 35) }}) < now()
                        )
                    )
                    or up.event_ts <= toDateTime(toStartOfMonth(
                        if(
                            s.status = 'canceled',
                            if(
                                lc.period_end is not null,
                                multiIf(
                                    si.interval = 'year',  addYears(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                                    si.interval = 'week',  addWeeks(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                                    si.interval = 'day',   addDays(lc.period_end,  toInt32(coalesce(si.interval_count, 1))),
                                    addMonths(lc.period_end, toInt32(coalesce(si.interval_count, 1)))
                                ),
                                assumeNotNull(coalesce(s.canceled_at, s.cancel_at))
                            ),
                            multiIf(
                                si.interval = 'year',  addYears(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                                si.interval = 'week',  addWeeks(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                                si.interval = 'day',   addDays(lc.period_end,  toInt32(coalesce(si.interval_count, 1))),
                                addMonths(lc.period_end, toInt32(coalesce(si.interval_count, 1)))
                            )
                        )
                    ))
                ),
                up.mrr_delta,
                0
            )))                                          as updates_after
        from update_prorations up
        inner join latest_cycle lc
            on up.source_id = lc.source_id
           and up.subscription_id = lc.subscription_id
        inner join {{ ref('stg_stripe__subscriptions') }} s
            on up.source_id = s.source_id
           and up.subscription_id = s.subscription_id
        left join subscription_intervals si
            on up.source_id = si.source_id
           and up.subscription_id = si.subscription_id
        group by up.source_id, up.subscription_id
    ),

-- First paid cycle minus any updates already booked before it. Anchoring
-- on paid_cycles.paid_rn=1 (not recurring_invoices.rn=1) means trial-
-- converted subs correctly emit `new` at their first real paid cycle —
-- previously the $0 trial at rn=1 took up the start slot and the first
-- paid cycle at rn=2 misfired as `changes` expansion. For subs with mid-
-- trial updates that carry real money (amount_paid > 0), those updates
-- are emitted as update_events and subtracted here so the running sum at
-- the first paid cycle equals monthly_mrr. The updates_in_cycle join keys
-- on recurring_invoices.event_ts, which matches paid_rn=1's event_ts (it
-- IS a recurring invoice, just the first with monthly_mrr > 0).
starts_raw as (
    select
        p.source_id,
        p.subscription_id,
        p.customer_id,
        p.event_ts,
        toInt64(p.monthly_mrr - coalesce(u.updates_in_window, 0)) as mrr_delta
    from paid_cycles p
    left join updates_in_cycle u
        on p.source_id = u.source_id
       and p.subscription_id = u.subscription_id
       and p.event_ts = u.cycle_ts
    where p.paid_rn = 1
      and p.monthly_mrr - coalesce(u.updates_in_window, 0) > 0
),

-- Cycle-to-cycle delta, minus any updates already booked in the window.
-- A zero effective delta means updates fully accounted for the change
-- and the cycle emits no separate event. Sourced from recurring_invoices
-- (not paid_cycles) because Stripe sometimes issues a final $0 cycle
-- after cancel — that cycle's contraction is the counterweight to the
-- prior chain so the running sum drains. paid_cycles excludes $0 rows,
-- which would leave that contraction unfired.
--
-- The first paid cycle (paid_cycles.paid_rn=1) is excluded here because
-- starts_raw emits a `new`/`reactivation` event for it. Without this
-- exclusion, a trial-converted sub would double-count: starts_raw fires
-- +monthly_mrr AND changes fires +monthly_mrr (against $0 trial baseline).
changes as (
    select
        r.source_id,
        r.subscription_id,
        r.customer_id,
        r.event_ts,
        toInt64(r.monthly_mrr - r.prev_monthly_mrr - coalesce(u.updates_in_window, 0))
                                                    as mrr_delta,
        if(
            r.monthly_mrr > r.prev_monthly_mrr + coalesce(u.updates_in_window, 0),
            'expansion',
            'contraction'
        )                                           as reason
    from recurring_invoices r
    left join updates_in_cycle u
        on r.source_id = u.source_id
       and r.subscription_id = u.subscription_id
       and r.event_ts = u.cycle_ts
    left join first_cycles fc
        on r.source_id = fc.source_id
       and r.subscription_id = fc.subscription_id
    where r.rn > 1
      and r.event_ts != coalesce(fc.first_cycle_ts, toDateTime(0))
      and r.monthly_mrr - r.prev_monthly_mrr - coalesce(u.updates_in_window, 0) != 0
),

-- Paid cycles with lagged prior monthly_mrr, for pair-fire mode only.
-- The main pipeline's `changes` CTE derives prev from recurring_invoices
-- so that Stripe's post-cancel $0 cycle triggers a draining contraction;
-- pair-fire skips that case entirely (emits 2 events per real cycle
-- transition), so we want the prev RESTRICTED to prior paid cycles.
paid_cycles_with_prev as (
    select
        source_id,
        subscription_id,
        customer_id,
        event_ts,
        monthly_mrr,
        paid_rn,
        lagInFrame(monthly_mrr) over (
            partition by source_id, subscription_id
            order by event_ts
        ) as prev_paid_monthly_mrr
    from paid_cycles
),

-- Pair-fire mode: for every cycle where plan rate changed, emit BOTH a
-- contraction of -prev_paid_monthly_mrr AND an expansion of +monthly_mrr.
-- Net matches the single-event `changes` delta; event count is 2× per
-- non-stable renewal. Controlled via dbt var `enable_pair_fire_cycles`.
changes_pair as (
    select
        p.source_id, p.subscription_id, p.customer_id, p.event_ts,
        -toInt64(p.prev_paid_monthly_mrr) as mrr_delta,
        'contraction' as reason
    from paid_cycles_with_prev p
    where p.paid_rn > 1
      and p.monthly_mrr != p.prev_paid_monthly_mrr
      and p.prev_paid_monthly_mrr > 0
    union all
    select
        p.source_id, p.subscription_id, p.customer_id, p.event_ts,
        toInt64(p.monthly_mrr) as mrr_delta,
        'expansion' as reason
    from paid_cycles_with_prev p
    where p.paid_rn > 1
      and p.monthly_mrr != p.prev_paid_monthly_mrr
      and p.monthly_mrr > 0
),

-- Churn delta = -(latest cycle monthly + updates after latest cycle). Skipped
-- when latest cycle is $0 AND there are no offsetting updates: in that case
-- the latest $0 cycle's own contraction event already zeros the running sum.
--
-- event_ts attribution: CM anchors churn to the MONTH OF THE FIRST MISSED
-- BILLING — i.e. the next expected cycle after the last paid period_end,
-- `toStartOfMonth(period_end + 1 interval)`: a sub whose last paid cycle ends
-- on Jan 3 lands in February (next cycle = Feb 3). Using period_end's month
-- directly would attribute it one month too early. The interval
-- comes from `subscription_intervals` (derived from invoice_lines, which
-- has 99%+ coverage). Fallback to canceled_at covers the rare case where
-- period_end is NULL (shouldn't happen due to the inner join on
-- latest_cycle, but kept for defensive robustness).
ends as (
    select
        s.source_id                                 as source_id,
        s.subscription_id                           as subscription_id,
        s.customer_id                               as customer_id,
        toDateTime(toStartOfMonth(
            if(
                lc.period_end is not null,
                multiIf(
                    si.interval = 'year',  addYears(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                    si.interval = 'week',  addWeeks(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                    si.interval = 'day',   addDays(lc.period_end,  toInt32(coalesce(si.interval_count, 1))),
                    -- month (default): also covers the fallback when interval
                    -- is missing, since most subs are billed monthly.
                    addMonths(lc.period_end, toInt32(coalesce(si.interval_count, 1)))
                ),
                assumeNotNull(coalesce(s.canceled_at, s.cancel_at))
            )
        )) as event_ts,
        -toInt64(lc.monthly_mrr + coalesce(ua.updates_after, 0)) as mrr_delta,
        'churn'                                     as reason
    from {{ ref('stg_stripe__subscriptions') }} s
    inner join latest_cycle lc
        on s.source_id = lc.source_id
       and s.subscription_id = lc.subscription_id
    left join updates_after_latest_cycle ua
        on s.source_id = ua.source_id
       and s.subscription_id = ua.subscription_id
    left join subscription_intervals si
        on s.source_id = si.source_id
       and s.subscription_id = si.subscription_id
    where s.status = 'canceled'
      and (s.canceled_at is not null or s.cancel_at is not null)
      and toYear(coalesce(s.canceled_at, s.cancel_at)) >= 1971
      and lc.monthly_mrr + coalesce(ua.updates_after, 0) > 0
),

-- Revenue-stopped churn: fire when a subscription's last paid cycle
-- period_end has passed (plus grace buffer) AND the sub is NOT already
-- canceled in Stripe (that case is handled by `ends`). Event timestamp
-- mirrors the `ends` CTE's convention: toStartOfMonth(period_end + 1
-- interval) = the month of the first missed billing. Prior to the
-- 2026-04-23 follow-up this CTE used toStartOfMonth(period_end) directly;
-- the +1 interval shift aligns with CM's actual churn-month attribution
-- (see the `ends` comment above for the empirical derivation).
--
-- Controlled by dbt vars:
--   use_inferred_churn: bool (default true) — master on/off switch.
--   revenue_stopped_churn_days: int (default 35) — days after period_end
--     we wait before firing. 35 days handles monthly-cycle jitter.
inferred_ends as (
    select
        s.source_id,
        s.subscription_id,
        s.customer_id,
        toDateTime(toStartOfMonth(
            multiIf(
                si.interval = 'year',  addYears(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                si.interval = 'week',  addWeeks(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                si.interval = 'day',   addDays(lc.period_end,  toInt32(coalesce(si.interval_count, 1))),
                addMonths(lc.period_end, toInt32(coalesce(si.interval_count, 1)))
            )
        )) as event_ts,
        -(lc.monthly_mrr + coalesce(ua.updates_after, 0)) as mrr_delta,
        'churn' as reason
    from {{ ref('stg_stripe__subscriptions') }} s
    inner join latest_cycle lc
        on s.source_id = lc.source_id and s.subscription_id = lc.subscription_id
    left join updates_after_latest_cycle ua
        on s.source_id = ua.source_id and s.subscription_id = ua.subscription_id
    left join subscription_intervals si
        on s.source_id = si.source_id and s.subscription_id = si.subscription_id
    left join ends e
        on s.source_id = e.source_id and s.subscription_id = e.subscription_id
    where {{ var('use_inferred_churn', true) }}
      -- Don't double-fire when explicit ends already handled it.
      and e.subscription_id is null
      -- Not yet canceled in Stripe AND period_end + grace has passed.
      and s.status != 'canceled'
      and addDays(lc.period_end, {{ var('revenue_stopped_churn_days', 35) }}) < now()
      and lc.monthly_mrr + coalesce(ua.updates_after, 0) > 0
),

-- Every customer-level churn timestamp (across all their subscriptions).
-- Includes both explicit Stripe-canceled subscriptions (ends) and
-- revenue-stopped inferred churns (inferred_ends), so that reactivation
-- detection via ASOF LEFT JOIN can match against either signal.
--
-- ClickHouse 24.10 limitation + workaround: UNION ALL of a named CTE that
-- itself has table-qualified column references (s.source_id, lc.*, etc.)
-- fails when the outer CTE is consumed by an ASOF LEFT JOIN:
--   "Resolve identifier 'source_id' from parent scope only supported for
--   constants and CTE. Actual s.source_id node type COLUMN."
--   (UNSUPPORTED_METHOD, version 24.10.4.191)
-- Workaround: inline the inferred_ends subquery directly here rather than
-- referencing the `inferred_ends` CTE by name.
--
-- Known limitation: inferred_ends only fires for subs whose status !=
-- 'canceled' at runtime. Subs that eventually got Stripe-canceled (after a
-- revenue-stopped period) are handled by `ends` at canceled_at, not by
-- inferred_ends at period_end. Reactivations that occurred DURING the
-- canceled sub's revenue-stopped window but before Stripe recorded
-- canceled_at may not be detected. Addressing this requires attributing
-- `ends` at period_end month — a larger refactor that is not done here.
customer_churns as (
    select source_id, customer_id, event_ts as churn_ts
    from ends
    union all
    -- Inferred revenue-stopped churns (subs still active in Stripe but
    -- last paid cycle period_end + grace has passed). Logic mirrors
    -- `inferred_ends` CTE above; inlined to work around ClickHouse 24.10
    -- ASOF LEFT JOIN + UNION ALL CTE identifier resolution limitation.
    -- event_ts formula matches `ends` / `inferred_ends` — next-missed-
    -- billing month per CM convention.
    select
        s.source_id, s.customer_id,
        toDateTime(toStartOfMonth(
            multiIf(
                si.interval = 'year',  addYears(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                si.interval = 'week',  addWeeks(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                si.interval = 'day',   addDays(lc.period_end,  toInt32(coalesce(si.interval_count, 1))),
                addMonths(lc.period_end, toInt32(coalesce(si.interval_count, 1)))
            )
        )) as churn_ts
    from {{ ref('stg_stripe__subscriptions') }} s
    inner join latest_cycle lc
        on s.source_id = lc.source_id and s.subscription_id = lc.subscription_id
    left join subscription_intervals si
        on s.source_id = si.source_id and s.subscription_id = si.subscription_id
    left join ends e
        on s.source_id = e.source_id and s.subscription_id = e.subscription_id
    where {{ var('use_inferred_churn', true) }}
      and e.subscription_id is null
      and s.status != 'canceled'
      and addDays(lc.period_end, {{ var('revenue_stopped_churn_days', 35) }}) < now()
      and lc.monthly_mrr > 0
),

-- For each subscription start, look up the most recent prior churn for the
-- same customer via ASOF LEFT JOIN. If that churn is within 30 days
-- (inclusive of same instant), reclassify as base-stream 'reactivation'.
-- ASOF returns NULL on c.* when no matching prior churn exists, which `if()`
-- handles as 'new'.
--
-- NOTE: last join condition uses `<=` so a same-instant churn+start (Stripe
-- cancel + resubscribe in the same webhook batch; or canceled_at == paid_at
-- for a reissued invoice) still matches as reactivation.
starts as (
    select
        s.source_id                                 as source_id,
        s.subscription_id                           as subscription_id,
        s.customer_id                               as customer_id,
        s.event_ts                                  as event_ts,
        s.mrr_delta                                 as mrr_delta,
        if(
            c.churn_ts is not null
            and dateDiff('day', c.churn_ts, s.event_ts) <= 30,
            'reactivation',
            'new'
        )                                           as reason
    from starts_raw s
    asof left join customer_churns c
        on s.source_id = c.source_id
       and s.customer_id = c.customer_id
       and c.churn_ts <= s.event_ts
),

    -- Emit each proration invoice as a single signed event. Updates after the
    -- churn cutoff are settlement artifacts and are excluded; otherwise churn
    -- overdraws running MRR and a later update repairs it back to zero.
    update_events as (
        select
            up.source_id, up.subscription_id, up.customer_id, up.event_ts,
            up.mrr_delta,
            multiIf(
                up.is_non_recurring_gap_event = 1 and up.mrr_delta < 0,
                'churn',
                up.is_non_recurring_gap_event = 1 and up.mrr_delta > 0,
                'reactivation',
                up.mrr_delta > 0,
                'expansion',
                'contraction'
            ) as reason
        from update_prorations up
        inner join latest_cycle lc
            on up.source_id = lc.source_id
           and up.subscription_id = lc.subscription_id
        inner join {{ ref('stg_stripe__subscriptions') }} s
            on up.source_id = s.source_id
           and up.subscription_id = s.subscription_id
        left join subscription_intervals si
            on up.source_id = si.source_id
           and up.subscription_id = si.subscription_id
        where
            not (
                (
                    s.status = 'canceled'
                    and (s.canceled_at is not null or s.cancel_at is not null)
                    and toYear(coalesce(s.canceled_at, s.cancel_at)) >= 1971
                )
                or (
                    {{ var('use_inferred_churn', true) }}
                    and s.status != 'canceled'
                    and addDays(lc.period_end, {{ var('revenue_stopped_churn_days', 35) }}) < now()
                )
            )
            or up.event_ts <= toDateTime(toStartOfMonth(
                if(
                    s.status = 'canceled',
                    if(
                        lc.period_end is not null,
                        multiIf(
                            si.interval = 'year',  addYears(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                            si.interval = 'week',  addWeeks(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                            si.interval = 'day',   addDays(lc.period_end,  toInt32(coalesce(si.interval_count, 1))),
                            addMonths(lc.period_end, toInt32(coalesce(si.interval_count, 1)))
                        ),
                        assumeNotNull(coalesce(s.canceled_at, s.cancel_at))
                    ),
                    multiIf(
                        si.interval = 'year',  addYears(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                        si.interval = 'week',  addWeeks(lc.period_end, toInt32(coalesce(si.interval_count, 1))),
                        si.interval = 'day',   addDays(lc.period_end,  toInt32(coalesce(si.interval_count, 1))),
                        addMonths(lc.period_end, toInt32(coalesce(si.interval_count, 1)))
                    )
                )
            ))
    )

-- =======================================================================
-- Manual-invoice branch (virtual subscriptions)
-- =======================================================================
-- `manual` billing_reason invoices are out-of-cycle enterprise billings
-- that don't carry a Stripe subscription. ChartMogul attributes them to
-- synthetic plans so totals match; we do the same via a virtual sub id
-- `manual:<customer>:<price>` sourced from stg_stripe__manual_mrr_items.
-- The (starts, changes, ends) shape mirrors the Stripe-native branch so
-- downstream marts (customer_mrr_monthly, mrr_daily, cohorts) need no
-- awareness of the distinction — they just see more subscriptions.

, manual_base as (
    select
        source_id,
        virtual_sub_id                              as subscription_id,
        customer_id,
        event_ts,
        monthly_mrr_cents                           as monthly_mrr,
        period_end,
        inferred_interval,
        inferred_interval_count,
        row_number() over (
            partition by source_id, virtual_sub_id
            order by event_ts
        )                                           as rn,
        lagInFrame(monthly_mrr_cents) over (
            partition by source_id, virtual_sub_id
            order by event_ts
        )                                           as prev_monthly_mrr,
        row_number() over (
            partition by source_id, virtual_sub_id
            order by event_ts desc
        )                                           as rn_desc,
        argMax(greatest(period_end, event_ts), event_ts) over (
            partition by source_id, virtual_sub_id
        )                                           as latest_period_end,
        argMax(monthly_mrr_cents, event_ts) over (
            partition by source_id, virtual_sub_id
        )                                           as latest_monthly_mrr,
        argMax(inferred_interval, event_ts) over (
            partition by source_id, virtual_sub_id
        )                                           as latest_interval,
        argMax(inferred_interval_count, event_ts) over (
            partition by source_id, virtual_sub_id
        )                                           as latest_interval_count
    from {{ ref('stg_stripe__manual_mrr_items') }}
),

manual_starts as (
    select
        source_id, subscription_id, customer_id, event_ts,
        toInt64(monthly_mrr)                       as mrr_delta,
        'new'                                      as reason
    from manual_base
    where rn = 1 and monthly_mrr > 0
),

manual_changes as (
    select
        source_id, subscription_id, customer_id, event_ts,
        toInt64(monthly_mrr - prev_monthly_mrr)    as mrr_delta,
        if(monthly_mrr > prev_monthly_mrr, 'expansion', 'contraction') as reason
    from manual_base
    where rn > 1 and monthly_mrr != prev_monthly_mrr
),

-- Ends: churn at `latest_period_end + interval` when that's already past.
-- Gives a full extra interval as grace so an annual renewal arriving a
-- month late doesn't look like churn+reactivation. For 'unknown' interval
-- (missing price/no recurring info) use the invoice's own period length as
-- the grace proxy — keeps ad-hoc enterprise schedules from appearing to
-- churn prematurely.
manual_ends as (
    select distinct
        source_id,
        subscription_id,
        customer_id,
        addDays(
            latest_period_end,
            multiIf(
                latest_interval = 'month', toInt32(30 * latest_interval_count),
                latest_interval = 'year',  toInt32(365 * latest_interval_count),
                latest_interval = 'week',  toInt32(7 * latest_interval_count),
                latest_interval = 'day',   toInt32(latest_interval_count),
                toInt32(30)
            )
        )                                           as event_ts,
        -toInt64(latest_monthly_mrr)               as mrr_delta,
        'churn'                                    as reason
    from manual_base
    where rn_desc = 1
      and latest_monthly_mrr > 0
      and addDays(
              latest_period_end,
              multiIf(
                  latest_interval = 'month', toInt32(30 * latest_interval_count),
                  latest_interval = 'year',  toInt32(365 * latest_interval_count),
                  latest_interval = 'week',  toInt32(7 * latest_interval_count),
                  latest_interval = 'day',   toInt32(latest_interval_count),
                  toInt32(30)
              )
          ) < today()
)

, base_events as (
    select * from starts
    {% if var('enable_pair_fire_cycles', false) %}
    union all select * from changes_pair
    {% else %}
    union all select * from changes
    {% endif %}
    union all select * from update_events
    union all select * from ends
    union all select * from inferred_ends
    union all select * from manual_starts
    union all select * from manual_changes
    union all select * from manual_ends
)

,
all_events as (
    select * from base_events
)
,

-- Annual-renewal fragmentation: when Stripe cancels sub_X and creates
-- sub_Y for the same customer at roughly the same time and roughly the
-- same MRR, ChartMogul treats it as continuation (no new/churn event).
-- We match (churn, new) pairs and retag both to 'renewal_continuation'
-- — a label that mrr_daily ignores when aggregating movement columns
-- (new_mrr, churn_mrr, etc.) but that still contributes to the running
-- MRR sum via sub-level balance (sub_X still nets to 0, sub_Y's start
-- becomes the "continuation" with the same positive delta).
--
-- Matching rule (conservative):
--   * same (source_id, customer_id)
--   * |churn_ts − new_ts| ≤ 7 days (2d pre, 7d post)
--   * new_mrr within 10% of abs(churn_mrr) — catches same price or
--     modest adjustments
renewal_pairs as (
    select distinct
        c.source_id                 as source_id,
        c.customer_id               as customer_id,
        c.subscription_id           as churn_sub,
        c.event_ts                  as churn_ts,
        n.subscription_id           as new_sub,
        n.event_ts                  as new_ts
    from all_events c
    inner join all_events n
        on c.source_id = n.source_id
       and c.customer_id = n.customer_id
    where c.reason = 'churn'
      -- 'reactivation' on the new side: same collapse applies — a churn
      -- immediately followed (within 7d) by a reactivation at matching
      -- MRR is a renewal, not a true churn+return-from-inactive.
      and n.reason in ('new', 'reactivation')
      and n.event_ts >= addDays(c.event_ts, -2)
      and n.event_ts <= addDays(c.event_ts, 7)
      and abs(toFloat64(c.mrr_delta) + toFloat64(n.mrr_delta))
          / greatest(abs(toFloat64(c.mrr_delta)), 1.0) <= 0.10
      -- Different subscription_id (don't collapse self-pairs if any)
      and c.subscription_id != n.subscription_id
),

-- Exact (subscription_id, event_ts) pairs to retag. DISTINCT avoids
-- duplicating events when a sub participates in two different pairs
-- (e.g. once as the churned side, once as the new side at a later date).
paired_events as (
    select distinct source_id, churn_sub as subscription_id, churn_ts as event_ts
    from renewal_pairs
    union distinct
    select distinct source_id, new_sub as subscription_id, new_ts as event_ts
    from renewal_pairs
)

-- Exclude internal/demo/test customers by email pattern — matches
-- ChartMogul's "data policy" filter. Patterns come from dbt var
-- `excluded_email_patterns` (every source) and the source's own rows of
-- revenue_dict.exclusions (macro excluded_customers, plan DT7c D12).
, excluded_customers as (
    {{ excluded_customers() }}
)

select
    e.source_id,
    e.subscription_id,
    e.customer_id,
    e.event_ts,
    e.mrr_delta,
    if(
        pe.subscription_id != ''
          and e.reason in ('churn', 'new', 'reactivation'),
        'renewal_continuation',
        e.reason
    )                                               as reason
from all_events e
left join paired_events pe
    on e.source_id = pe.source_id
   and e.subscription_id = pe.subscription_id
   and e.event_ts = pe.event_ts
where (e.source_id, e.customer_id) not in (
    select source_id, customer_id from excluded_customers
)
