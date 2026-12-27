{{
    config(
        order_by='(source_id, subscription_id, event_ts)'
    )
}}

-- ChartMogul-style movement labels over a selectable base event stream.
--
-- `mrr_event_source = legacy` keeps the existing subscription-level extractor.
-- `mrr_event_source = invoice_line_replay` uses ordered invoice-line item
-- states, preserving same-timestamp activities before customer-level labeling.

with legacy_base_events as (
    {% if var('mrr_event_source', 'legacy') == 'invoice_line_replay' %}
    select
        source_id,
        subscription_id,
        customer_id,
        event_ts,
        toInt64(mrr_delta) as mrr_delta,
        reason,
        source,
        subscription_item_id,
        invoice_id,
        line_id,
        line_order,
        event_order,
        state_kind,
        previous_item_mrr_cents,
        current_item_mrr_cents,
        toInt8(active_delta) as active_delta,
        toInt8(previous_item_active) as previous_item_active,
        toInt8(current_item_active) as current_item_active
    from {{ ref('subscription_mrr_line_replay_events') }}
    {% else %}
    select
        source_id,
        subscription_id,
        customer_id,
        event_ts,
        toInt64(mrr_delta) as mrr_delta,
        reason,
        'legacy' as source,
        '' as subscription_item_id,
        '' as invoice_id,
        '' as line_id,
        toUInt32(0) as line_order,
        toUInt64(toUnixTimestamp(event_ts)) * 1000000000 as event_order,
        '' as state_kind,
        toInt64(0) as previous_item_mrr_cents,
        toInt64(0) as current_item_mrr_cents,
        toInt8(0) as active_delta,
        toInt8(0) as previous_item_active,
        toInt8(0) as current_item_active
    from {{ ref('subscription_mrr_base_events') }}
    {% endif %}
),

{% if var('mrr_event_source', 'legacy') == 'legacy' %}
legacy_sub_mrr_before_nonpaid as (
    select
        c.source_id,
        c.invoice_id,
        toInt64(coalesce(sum(if(
            b.event_ts < c.event_ts,
            b.mrr_delta,
            0
        )), 0)) as prior_sub_mrr
    from {{ ref('subscription_mrr_nonpaid_recurring_candidates') }} c
    left join legacy_base_events b
        on c.source_id = b.source_id
       and c.subscription_id = b.subscription_id
    group by c.source_id, c.invoice_id
),

-- Some enterprise customers started as a paid manual invoice and were later
-- moved onto a Stripe subscription whose first open cycle covers the same
-- service period. ChartMogul treats that as a continuation/expansion, not a
-- separate new subscription plus later manual churn.
manual_bridge_by_invoice as (
    select
        c.source_id,
        c.invoice_id,
        any(m.virtual_sub_id) as virtual_sub_id,
        toInt64(sum(m.monthly_mrr_cents)) as manual_mrr
    from {{ ref('subscription_mrr_nonpaid_recurring_candidates') }} c
    inner join {{ ref('stg_stripe__manual_mrr_items') }} m
        on c.source_id = m.source_id
       and c.customer_id = m.customer_id
    where abs(dateDiff('day', m.period_start, c.period_start)) <= 1
      and abs(dateDiff('day', m.period_end, c.period_end)) <= 1
    group by c.source_id, c.invoice_id
),

manual_same_day_override as (
    select distinct
        c.source_id as source_id,
        c.invoice_id as invoice_id
    from {{ ref('subscription_mrr_nonpaid_recurring_candidates') }} c
    inner join {{ ref('stg_stripe__manual_mrr_items') }} m
        on c.source_id = m.source_id
       and c.customer_id = m.customer_id
    where abs(dateDiff('day', m.event_ts, c.event_ts)) <= 1
      and abs(m.monthly_mrr_cents - c.monthly_mrr) <= 1
),

supplemental_nonpaid_events_raw as (
    select
        c.source_id as source_id,
        c.subscription_id as subscription_id,
        c.customer_id as customer_id,
        c.event_ts as event_ts,
        c.invoice_id as invoice_id,
        c.monthly_mrr as monthly_mrr,
        if(
            p.prior_sub_mrr != 0,
            p.prior_sub_mrr,
            coalesce(m.manual_mrr, toInt64(0))
        ) as baseline_mrr,
        toInt64(c.monthly_mrr - if(
            p.prior_sub_mrr != 0,
            p.prior_sub_mrr,
            coalesce(m.manual_mrr, toInt64(0))
        )) as mrr_delta
    from {{ ref('subscription_mrr_nonpaid_recurring_candidates') }} c
    left join legacy_sub_mrr_before_nonpaid p
        on c.source_id = p.source_id
       and c.invoice_id = p.invoice_id
    left join manual_bridge_by_invoice m
        on c.source_id = m.source_id
       and c.invoice_id = m.invoice_id
    left join manual_same_day_override o
        on c.source_id = o.source_id
       and c.invoice_id = o.invoice_id
    where c.monthly_mrr > 0
      and o.invoice_id = ''
),

supplemental_nonpaid_events as (
    select
        r.source_id as source_id,
        r.subscription_id as subscription_id,
        r.customer_id as customer_id,
        r.event_ts as event_ts,
        r.mrr_delta as mrr_delta,
        'non_paid_recurring_invoice' as reason,
        'non_paid_recurring_invoice' as source,
        '' as subscription_item_id,
        r.invoice_id as invoice_id,
        '' as line_id,
        toUInt32(0) as line_order,
        toUInt64(toUnixTimestamp(r.event_ts)) * 1000000000 + 1 as event_order,
        '' as state_kind,
        toInt64(r.baseline_mrr) as previous_item_mrr_cents,
        toInt64(r.monthly_mrr) as current_item_mrr_cents,
        toInt8(0) as active_delta,
        toInt8(0) as previous_item_active,
        toInt8(0) as current_item_active
    from supplemental_nonpaid_events_raw as r
    where r.mrr_delta != 0
),

supplemented_subscriptions as (
    select
        s.source_id as source_id,
        s.subscription_id as subscription_id,
        min(s.event_ts) as first_nonpaid_ts
    from supplemental_nonpaid_events as s
    group by s.source_id, s.subscription_id
),

manual_bridge_virtual_subs as (
    select distinct
        m.source_id as source_id,
        m.virtual_sub_id as subscription_id
    from manual_bridge_by_invoice as m
),
{% endif %}

base_events as (
    {% if var('mrr_event_source', 'legacy') == 'legacy' %}
    select
        l.source_id as source_id,
        l.subscription_id as subscription_id,
        l.customer_id as customer_id,
        l.event_ts as event_ts,
        l.mrr_delta as mrr_delta,
        l.reason as reason,
        l.source as source,
        l.subscription_item_id as subscription_item_id,
        l.invoice_id as invoice_id,
        l.line_id as line_id,
        l.line_order as line_order,
        l.event_order as event_order,
        l.state_kind as state_kind,
        l.previous_item_mrr_cents as previous_item_mrr_cents,
        l.current_item_mrr_cents as current_item_mrr_cents,
        l.active_delta as active_delta,
        l.previous_item_active as previous_item_active,
        l.current_item_active as current_item_active
    from legacy_base_events l
    left join supplemented_subscriptions ss
        on l.source_id = ss.source_id
       and l.subscription_id = ss.subscription_id
    left join manual_bridge_virtual_subs mb
        on l.source_id = mb.source_id
       and l.subscription_id = mb.subscription_id
    where not (
        mb.subscription_id != ''
        and l.reason = 'churn'
    )
      and not (
        ss.subscription_id != ''
        and l.reason in ('new', 'reactivation')
        and l.mrr_delta > 0
        and l.event_ts > ss.first_nonpaid_ts
    )
    union all
    select * from supplemental_nonpaid_events
    {% else %}
    select * from legacy_base_events
    {% endif %}
),

-- Excluded customers: repository default patterns for every source, plus the source's own rows of
-- revenue_dict.exclusions (macro excluded_customers, plan DT7c D12).
excluded_customers as (
    {{ excluded_customers() }}
),

filtered_base_events as (
    select b.*
    from base_events b
    left join excluded_customers x
        on b.source_id = x.source_id
       and b.customer_id = x.customer_id
    where x.customer_id = ''
),

-- ===== Manual MRR overrides (a deliberate addition to the methodology). Applied to the subscription-level base stream, before
-- any customer-level running balance or label is computed, so balances, movement kinds, lifecycle
-- bursts and the final stream all derive from the overridden amounts, and
-- subscription_mrr, mrr_daily, customer_mrr_monthly, the cohorts and the facts view read one stream.
-- With no override rows this stage returns `filtered_base_events` unchanged (origin '').

-- Overrides of customers that are not excluded; a window must have a positive length.
live_overrides as (
    select *
    from (
        {{ mrr_overrides() }}
    )
    where customer_id != ''
      and (to_ts is null or to_ts > from_ts)
      and (source_id, customer_id) not in (
          select source_id, customer_id from excluded_customers
      )
),

-- The base events of every overridden subscription, to read its computed MRR (and active item count)
-- at an instant.
override_sub_history as (
    select
        source_id,
        subscription_id,
        groupArray((event_ts, mrr_delta, active_delta)) as evs
    from filtered_base_events
    where (source_id, subscription_id) in (
        select source_id, subscription_id from live_overrides
    )
    group by source_id, subscription_id
),

override_windows as (
    select
        source_id,
        subscription_id,
        groupArray((from_ts, ifNull(to_ts, toDateTime('2100-01-01 00:00:00', 'UTC')))) as ws
    from live_overrides
    group by source_id, subscription_id
),

-- Base events inside a window are replaced: they leave the stream.
kept_base_events as (
    select
        b.source_id as source_id,
        b.subscription_id as subscription_id,
        b.customer_id as customer_id,
        b.event_ts as event_ts,
        b.mrr_delta as mrr_delta,
        b.reason as reason,
        b.source as source,
        b.subscription_item_id as subscription_item_id,
        b.invoice_id as invoice_id,
        b.line_id as line_id,
        b.line_order as line_order,
        b.event_order as event_order,
        b.state_kind as state_kind,
        b.previous_item_mrr_cents as previous_item_mrr_cents,
        b.current_item_mrr_cents as current_item_mrr_cents,
        b.active_delta as active_delta,
        b.previous_item_active as previous_item_active,
        b.current_item_active as current_item_active,
        '' as origin
    from filtered_base_events b
    left join override_windows w
        on b.source_id = w.source_id
       and b.subscription_id = w.subscription_id
    where not ifNull(arrayExists(x -> x.1 <= b.event_ts and b.event_ts < x.2, w.ws), 0)
),

-- One movement at the start (override minus the computed MRR just before) and, for a closed
-- window, one at the end (the computed MRR just before the end, back from the override). The
-- computed MRR is the sum of all base events of the subscription before that instant, including
-- those inside the window. A movement exists only from the day it is effective: one dated after
-- today is not written (the same day cut as mrr_daily, which stops at today()), so a window that
-- starts in the future changes nothing yet and an override still in force has no end movement.
-- Order at one instant: windows of a subscription may touch (one ends where the next starts; they
-- cannot overlap), so the end movement (line_order 0) sorts before the start movement (line_order 1) in
-- every window function below (order by event_ts, event_order, subscription_id, invoice_id, line_order,
-- line_id). The balance then goes back to the computed MRR before it goes to the next override. The two
-- movements of one subscription can never tie on that key, so the order is total.
-- The replay source also tracks the active item count: the override leaves one active item when it
-- is above zero, none otherwise.
override_points as (
    select
        o.source_id as source_id,
        o.subscription_id as subscription_id,
        o.customer_id as customer_id,
        o.override_id as override_id,
        o.from_ts as event_ts,
        toUInt32(1) as line_order,
        o.override_mrr
            - toInt64(arraySum(x -> x.2, arrayFilter(x -> x.1 < o.from_ts, h.evs))) as mrr_delta,
        {% if var('mrr_event_source', 'legacy') == 'invoice_line_replay' %}
        toInt8(if(o.override_mrr > 0, 1, 0)
            - arraySum(x -> x.3, arrayFilter(x -> x.1 < o.from_ts, h.evs))) as active_delta
        {% else %}
        toInt8(0) as active_delta
        {% endif %}
    from live_overrides o
    left join override_sub_history h
        on o.source_id = h.source_id
       and o.subscription_id = h.subscription_id
    where toDate(o.from_ts) <= today()
    union all
    select
        o.source_id,
        o.subscription_id,
        o.customer_id,
        o.override_id,
        assumeNotNull(o.to_ts),
        toUInt32(0),
        toInt64(arraySum(x -> x.2, arrayFilter(x -> x.1 < o.to_ts, h.evs))) - o.override_mrr,
        {% if var('mrr_event_source', 'legacy') == 'invoice_line_replay' %}
        toInt8(arraySum(x -> x.3, arrayFilter(x -> x.1 < o.to_ts, h.evs))
            - if(o.override_mrr > 0, 1, 0))
        {% else %}
        toInt8(0)
        {% endif %}
    from live_overrides o
    left join override_sub_history h
        on o.source_id = h.source_id
       and o.subscription_id = h.subscription_id
    where o.to_ts is not null
      and toDate(o.to_ts) <= today()
),

-- The movement kind (reason) is left empty here: `classified` sets it at customer level from the
-- final balances, like for every other event.
override_base_events as (
    select
        source_id,
        subscription_id,
        customer_id,
        event_ts,
        mrr_delta,
        '' as reason,
        '{{ var("mrr_event_source") }}' as source,
        '' as subscription_item_id,
        '' as invoice_id,
        '' as line_id,
        line_order,
        toUInt64(0) as event_order,
        'mrr_override' as state_kind,
        toInt64(0) as previous_item_mrr_cents,
        toInt64(0) as current_item_mrr_cents,
        active_delta,
        toInt8(0) as previous_item_active,
        toInt8(0) as current_item_active,
        concat('override:', override_id) as origin
    from override_points
    where mrr_delta != 0 or active_delta != 0
),

overridden_base_events as (
    select * from kept_base_events
    union all
    select * from override_base_events
),

customer_event_running as (
    select
        *,
        toInt64(sum(mrr_delta) over (
            partition by source_id, customer_id
            order by event_ts, event_order, subscription_id, invoice_id, line_order, line_id
            rows between unbounded preceding and current row
        )) as customer_mrr_after,
        toInt64(sum(active_delta) over (
            partition by source_id, customer_id
            order by event_ts, event_order, subscription_id, invoice_id, line_order, line_id
            rows between unbounded preceding and current row
        )) as customer_active_items_after
    from overridden_base_events
),

customer_event_balances_base as (
    select
        *,
        toInt64(customer_mrr_after - mrr_delta) as customer_mrr_before,
        toInt64(customer_active_items_after - active_delta) as customer_active_items_before,
        if(
            source = 'invoice_line_replay',
            customer_active_items_after > 0,
            customer_mrr_after > 0
        ) as customer_active_after,
        if(
            source = 'invoice_line_replay',
            customer_active_items_after - active_delta > 0,
            customer_mrr_after - mrr_delta > 0
        ) as customer_active_before
    from customer_event_running
),

customer_event_balances as (
    select
        *,
        coalesce(max(if(customer_active_after, 1, 0)) over (
            partition by source_id, customer_id
            order by event_ts, event_order, subscription_id, invoice_id, line_order, line_id
            rows between unbounded preceding and 1 preceding
        ), 0) as had_prior_active_state
    from customer_event_balances_base
),

classified as (
    select
        source_id,
        subscription_id,
        customer_id,
        event_ts,
        mrr_delta,
        multiIf(
            reason = 'renewal_continuation',
            'renewal_continuation',
            mrr_delta < 0
                and customer_active_before
                and not customer_active_after,
            'churn',
            mrr_delta < 0,
            'contraction',
            mrr_delta > 0
                and not customer_active_before
                and customer_active_after
                and had_prior_active_state = 1,
            'reactivation',
            mrr_delta > 0
                and not customer_active_before
                and customer_active_after,
            'new',
            mrr_delta > 0,
            'expansion',
            mrr_delta = 0
                and active_delta != 0
                and not customer_active_before
                and customer_active_after
                and had_prior_active_state = 1,
            'reactivation',
            mrr_delta = 0
                and active_delta != 0
                and not customer_active_before
                and customer_active_after,
            'new',
            mrr_delta = 0
                and active_delta != 0
                and customer_active_before
                and not customer_active_after,
            'churn',
            mrr_delta = 0,
            'active_state_only',
            reason
        ) as reason,
        source,
        subscription_item_id,
        invoice_id,
        line_id,
        line_order,
        event_order,
        state_kind,
        previous_item_mrr_cents,
        current_item_mrr_cents,
        active_delta,
        previous_item_active,
        current_item_active,
        customer_mrr_before,
        customer_mrr_after,
        customer_active_items_before,
        customer_active_items_after,
        customer_active_before,
        customer_active_after,
        origin
    from customer_event_balances
),

lifecycle_rows as (
    select
        *,
        lagInFrame(event_ts, 1, toDateTime(0)) over (
            partition by source_id, customer_id
            order by event_ts, event_order, subscription_id, invoice_id, line_order, line_id
        ) as previous_lifecycle_ts
    from classified
    where source = 'invoice_line_replay'
      and reason in ('churn', 'reactivation')
),

lifecycle_rows_with_burst as (
    select
        *,
        sum(if(
            previous_lifecycle_ts = toDateTime(0)
            or dateDiff('second', previous_lifecycle_ts, event_ts) > 600,
            1,
            0
        )) over (
            partition by source_id, customer_id
            order by event_ts, event_order, subscription_id, invoice_id, line_order, line_id
        ) as lifecycle_burst_id
    from lifecycle_rows
),

lifecycle_rows_ranked as (
    select
        *,
        row_number() over (
            partition by source_id, customer_id, lifecycle_burst_id
            order by event_ts desc, event_order desc, subscription_id desc, invoice_id desc, line_order desc, line_id desc
        ) as lifecycle_rank_desc
    from lifecycle_rows_with_burst
),

lifecycle_bursts as (
    select
        source_id,
        customer_id,
        lifecycle_burst_id,
        countIf(reason = 'churn') as churn_count,
        countIf(reason = 'reactivation') as reactivation_count,
        toInt64(sum(mrr_delta)) as net_mrr_delta,
        toInt8(sum(active_delta)) as net_active_delta
    from lifecycle_rows_ranked
    group by source_id, customer_id, lifecycle_burst_id
),

classified_with_lifecycle_bursts as (
    select
        c.source_id as source_id,
        c.subscription_id as subscription_id,
        c.customer_id as customer_id,
        c.event_ts as event_ts,
        c.mrr_delta as mrr_delta,
        c.reason as reason,
        c.source as source,
        c.subscription_item_id as subscription_item_id,
        c.invoice_id as invoice_id,
        c.line_id as line_id,
        c.line_order as line_order,
        c.event_order as event_order,
        c.state_kind as state_kind,
        c.previous_item_mrr_cents as previous_item_mrr_cents,
        c.current_item_mrr_cents as current_item_mrr_cents,
        c.active_delta as active_delta,
        c.previous_item_active as previous_item_active,
        c.current_item_active as current_item_active,
        c.customer_mrr_before as customer_mrr_before,
        c.customer_mrr_after as customer_mrr_after,
        c.customer_active_items_before as customer_active_items_before,
        c.customer_active_items_after as customer_active_items_after,
        c.customer_active_before as customer_active_before,
        c.customer_active_after as customer_active_after,
        c.origin as origin,
        coalesce(lr.lifecycle_burst_id, toUInt64(0)) as lifecycle_burst_id,
        coalesce(lr.lifecycle_rank_desc, toUInt64(0)) as lifecycle_rank_desc,
        coalesce(lb.churn_count, toUInt64(0)) as burst_churn_count,
        coalesce(lb.reactivation_count, toUInt64(0)) as burst_reactivation_count,
        coalesce(lb.net_mrr_delta, toInt64(0)) as burst_net_mrr_delta,
        coalesce(lb.net_active_delta, toInt8(0)) as burst_net_active_delta
    from classified c
    left join lifecycle_rows_ranked lr
        on c.source_id = lr.source_id
       and c.customer_id = lr.customer_id
       and c.subscription_id = lr.subscription_id
       and c.event_ts = lr.event_ts
       and c.event_order = lr.event_order
       and c.invoice_id = lr.invoice_id
       and c.line_order = lr.line_order
       and c.line_id = lr.line_id
       and c.origin = lr.origin
    left join lifecycle_bursts lb
        on lr.source_id = lb.source_id
       and lr.customer_id = lb.customer_id
       and lr.lifecycle_burst_id = lb.lifecycle_burst_id
),

rebucketed as (
    select
        source_id,
        subscription_id,
        customer_id,
        event_ts,
        multiIf(
            burst_churn_count > 0
                and burst_reactivation_count > 0
                and reason in ('churn', 'reactivation')
                and lifecycle_rank_desc = 1,
            burst_net_mrr_delta,
            burst_churn_count > 0
                and burst_reactivation_count > 0
                and reason in ('churn', 'reactivation'),
            toInt64(0),
            mrr_delta
        ) as mrr_delta,
        multiIf(
            burst_churn_count > 0
                and burst_reactivation_count > 0
                and reason in ('churn', 'reactivation')
                and lifecycle_rank_desc = 1
                and burst_net_mrr_delta > 0,
            'expansion',
            burst_churn_count > 0
                and burst_reactivation_count > 0
                and reason in ('churn', 'reactivation')
                and lifecycle_rank_desc = 1
                and burst_net_mrr_delta < 0,
            'contraction',
            burst_churn_count > 0
                and burst_reactivation_count > 0
                and reason in ('churn', 'reactivation'),
            'active_state_only',
            reason
        ) as reason,
        source,
        subscription_item_id,
        invoice_id,
        line_id,
        line_order,
        event_order,
        state_kind,
        previous_item_mrr_cents,
        current_item_mrr_cents,
        multiIf(
            burst_churn_count > 0
                and burst_reactivation_count > 0
                and reason in ('churn', 'reactivation')
                and lifecycle_rank_desc = 1,
            burst_net_active_delta,
            burst_churn_count > 0
                and burst_reactivation_count > 0
                and reason in ('churn', 'reactivation'),
            toInt8(0),
            active_delta
        ) as active_delta,
        previous_item_active,
        current_item_active,
        customer_mrr_before,
        customer_mrr_after,
        customer_active_items_before,
        customer_active_items_after,
        customer_active_before,
        customer_active_after,
        origin
    from classified_with_lifecycle_bursts
)

select
    source_id,
    subscription_id,
    customer_id,
    event_ts,
    mrr_delta,
    reason,
    source,
    subscription_item_id,
    invoice_id,
    line_id,
    line_order,
    event_order,
    state_kind,
    previous_item_mrr_cents,
    current_item_mrr_cents,
    active_delta,
    previous_item_active,
    current_item_active,
    customer_mrr_before,
    customer_mrr_after,
    customer_active_items_before,
    customer_active_items_after,
    customer_active_before,
    customer_active_after,
    origin
from rebucketed
where reason != 'active_state_only'
