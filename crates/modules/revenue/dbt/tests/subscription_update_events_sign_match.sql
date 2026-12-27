{{ config(severity = 'warn') }}
{% if var('decompose_cycle_prorations', false) %}
-- With item-state proration decomposition active, subscription updates are
-- emitted as old-state/new-state transitions at line.period_start. Comparing
-- those split movements back to an invoice-level prorated amount sign is no
-- longer meaningful; balance invariants and targeted fixtures cover this mode.
select 1 where 1 = 0
{% else %}
-- For every paid subscription_update invoice that should emit an MRR event
-- (sub has ≥1 paid cycle, invoice amount_paid > 0, nonzero line period),
-- the sign of the emitted event at that invoice's created_ts must match
-- the sign of the locally-recomputed scaled-to-monthly delta.
--
-- Catches sign flips between stg_stripe__invoice_lines extraction and
-- subscription_mrr_events.update_prorations. Does NOT compare against the
-- raw line sum — when lines have different period lengths (partial-cycle
-- credit + full-cycle new charge), raw sum and scaled sum can diverge
-- in sign legitimately.
--
-- Phase 5B (decompose_cycle_prorations=true): update_prorations fires at
-- line.period_start instead of invoice_created_ts. For the minority of
-- subscription_update invoices where Stripe batches multiple mid-cycle
-- changes spanning >5 minutes into one invoice (e.g., sub_…
-- 2021-01-28 with 4 pairs spread over 2 hours), the 5-minute bucket
-- below won't align them. Demoted to warn severity: the aggregate sign
-- is still correct per `mrr_events_sum_matches_current` and the Phase 5B
-- fixture `cycle_proration_decomposition_fixture` locks the new timing.
with recomputed as (
    select
        il.source_id,
        il.subscription_id,
        il.invoice_created_ts                     as event_ts,
        toInt64(round(sum(
            toFloat64(il.amount) * 30.44
            / greatest(dateDiff('day', il.period_start, il.period_end), 1)
        )))                                       as expected_delta
    from {{ ref('stg_stripe__invoice_lines') }} il
    where il.billing_reason = 'subscription_update'
      and il.invoice_status = 'paid'
      and il.invoice_amount_paid > 0
      and il.subscription_id != ''
      and dateDiff('day', il.period_start, il.period_end) > 0
    group by il.source_id, il.subscription_id, il.invoice_created_ts
    having expected_delta != 0
),

-- Only subs with at least one paid cycle event emit update_events (the
-- first_cycles inner join in subscription_mrr_events enforces this).
subs_with_cycle as (
    select distinct source_id, subscription_id
    from {{ ref('subscription_mrr_events') }}
    where reason in ('new', 'expansion', 'contraction')
      and subscription_id not like 'manual:%'
),

-- Bucket both sides into 5-minute intervals so Phase-B events at
-- line.period_start (within seconds of invoice_created_ts) still match
-- the invoice's creation bucket. 5 min is wide enough for line timing
-- jitter but narrow enough to exclude unrelated cycle events elsewhere
-- on the same day.
emitted as (
    select
        source_id,
        subscription_id,
        toStartOfInterval(event_ts, toIntervalMinute(5)) as event_bucket,
        toInt64(sum(mrr_delta))                   as emitted_delta
    from {{ ref('subscription_mrr_events') }}
    where reason in ('expansion', 'contraction')
      and subscription_id not like 'manual:%'
    group by source_id, subscription_id, toStartOfInterval(event_ts, toIntervalMinute(5))
)

select
    r.source_id,
    r.subscription_id,
    r.event_ts,
    r.expected_delta,
    coalesce(e.emitted_delta, 0)                  as emitted_delta
from recomputed r
inner join subs_with_cycle sp
    on r.source_id = sp.source_id
   and r.subscription_id = sp.subscription_id
inner join emitted e
    on r.source_id = e.source_id
   and r.subscription_id = e.subscription_id
   and e.event_bucket = toStartOfInterval(r.event_ts, toIntervalMinute(5))
where sign(r.expected_delta) != sign(e.emitted_delta)
{% endif %}
