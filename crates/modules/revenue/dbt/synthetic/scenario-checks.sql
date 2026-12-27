-- DT7c scenario checks (plan 2026-10-28-dt7c-revenue, F6 and F7). They need the seed with
-- `seed --scenarios`: `run.sh check scenario-checks.sql` replaces ${build} with the build schema.
-- Scenario customers: cus_DT7cSeed0001 paid and was then deleted; cus_DT7cSeed0002 (source demo) and
-- cus_DT7cSeed0003 (source demo2) share an e-mail and the exclusion row is for demo only;
-- cus_DT7cSeed0004 is fetched in 2026-06 (after the cutoff of cutoff-checks.sql). All four are clones of
-- customer 4 of the base seed (yearly, 5000, new 2024-03). Three MRR overrides are on base subscriptions.

-- ===== F6a tombstones =====================================================================
SELECT throwIf(count() != 0, 'tombstone: the deleted customer or an earlier version of it is in stg_stripe__customers')
FROM ${build}.stg_stripe__customers
WHERE source_id = 'demo' AND (customer_id = 'cus_DT7cSeed0001' OR email = 'billing@pelicanrow.example' OR customer_name = 'Pelican Row Studio');

-- Cohorts of the 4 grains: 9 customers of the base seed, plus the late-fetched one. Not the deleted
-- customer and not the excluded one (the demo2 customer is a cohort member of its own source).
SELECT throwIf(
    (SELECT sum(cohort_size) FROM ${build}.cohort_matrix WHERE source_id = 'demo' AND period_offset = 0) != 10
 OR (SELECT sum(cohort_size) FROM ${build}.cohort_matrix_weekly WHERE source_id = 'demo' AND period_offset = 0) != 10
 OR (SELECT sum(cohort_size) FROM ${build}.cohort_matrix_quarterly WHERE source_id = 'demo' AND period_offset = 0) != 10
 OR (SELECT sum(cohort_size) FROM ${build}.cohort_matrix_yearly WHERE source_id = 'demo' AND period_offset = 0) != 10,
    'tombstone: a cohort matrix does not hold exactly the 10 live customers of source demo');

SELECT throwIf(count() != 0, 'tombstone: the deleted draft invoice is in stg_stripe__invoices or stg_stripe__invoice_lines')
FROM (SELECT invoice_id FROM ${build}.stg_stripe__invoices WHERE invoice_id = 'in_DT7cSeedDraft01'
      UNION ALL SELECT invoice_id FROM ${build}.stg_stripe__invoice_lines WHERE invoice_id = 'in_DT7cSeedDraft01');

-- The newest live version of an object still wins (the rename fetched in 2026-06 is in the full build).
SELECT throwIf(count() != 1, 'latest version: expected the renamed customer cus_DT7bSeed0001')
FROM ${build}.stg_stripe__customers
WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0001' AND customer_name = 'Quill Harbor Studio (renamed)';

-- ===== F6c source-aware exclusions ========================================================
SELECT throwIf(count() != 0, 'exclusion: the demo customer with the excluded e-mail still has MRR events')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7cSeed0002';

SELECT throwIf(count() != 0, 'exclusion: the excluded demo customer is in customer_mrr_monthly')
FROM ${build}.customer_mrr_monthly WHERE source_id = 'demo' AND customer_id = 'cus_DT7cSeed0002';

SELECT throwIf(sumIf(mrr_delta, reason = 'new') != 5000,
               'exclusion: the demo2 customer sharing the e-mail must be kept (new +5000)')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo2' AND customer_id = 'cus_DT7cSeed0003';

SELECT throwIf(sum(cohort_size) != 1, 'exclusion: expected the demo2 customer in the cohorts of source demo2')
FROM ${build}.cohort_matrix WHERE source_id = 'demo2' AND period_offset = 0;

-- ===== F7 MRR overrides ===================================================================
-- Closed window on sub_DT7bSeed0002 (9000, 2024-04-02 12:00 to 2024-06-15 12:00): the computed expansion
-- of 2024-04-27 (+3000) is replaced by +4000 at the start and -1000 at the end.
SELECT throwIf(
    countIf(origin = 'override:ovr_DT7cSeed0001') != 2
 OR sumIf(mrr_delta, origin = 'override:ovr_DT7cSeed0001' AND event_ts = toDateTime('2024-04-02 12:00:00', 'UTC')) != 4000
 OR countIf(origin = 'override:ovr_DT7cSeed0001' AND event_ts = toDateTime('2024-04-02 12:00:00', 'UTC') AND reason = 'expansion') != 1
 OR sumIf(mrr_delta, origin = 'override:ovr_DT7cSeed0001' AND event_ts = toDateTime('2024-06-15 12:00:00', 'UTC')) != -1000
 OR countIf(origin = 'override:ovr_DT7cSeed0001' AND event_ts = toDateTime('2024-06-15 12:00:00', 'UTC') AND reason = 'contraction') != 1,
    'override closed: expected expansion +4000 at the start and contraction -1000 at the end of the window')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo' AND subscription_id = 'sub_DT7bSeed0002';

SELECT throwIf(countIf(origin = '' AND event_ts >= toDateTime('2024-04-02 12:00:00', 'UTC') AND event_ts < toDateTime('2024-06-15 12:00:00', 'UTC')) != 0
            OR countIf(origin = '' AND toStartOfMonth(event_ts) = toDate('2024-04-01')) != 0,
               'override closed: a computed event of the subscription inside the window was kept')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo' AND subscription_id = 'sub_DT7bSeed0002';

SELECT throwIf(sumIf(mrr, snapshot_month = toDate('2024-03-01')) != 5000
            OR sumIf(mrr, snapshot_month = toDate('2024-04-01')) != 9000
            OR sumIf(mrr, snapshot_month = toDate('2024-05-01')) != 9000
            OR sumIf(mrr, snapshot_month = toDate('2024-06-01')) != 8000
            OR sumIf(mrr, snapshot_month = toDate('2024-07-01')) != 8000,
               'override closed: customer_mrr_monthly expected 5000, 9000, 9000 (window), 8000, 8000 (computed)')
FROM ${build}.customer_mrr_monthly WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0002';

-- Open window of 0 on sub_DT7bSeed0003 from 2024-09-02 12:00: a churn of -6000, and the computed terminal
-- churn of 2026 (inside the window) is gone.
SELECT throwIf(countIf(origin = 'override:ovr_DT7cSeed0002') != 1
            OR sumIf(mrr_delta, origin = 'override:ovr_DT7cSeed0002' AND reason = 'churn' AND event_ts = toDateTime('2024-09-02 12:00:00', 'UTC')) != -6000
            OR countIf(origin = '' AND event_ts >= toDateTime('2024-09-02 12:00:00', 'UTC')) != 0
            OR sum(mrr_delta) != 0,
               'override open zero: expected one churn -6000 at 2024-09-02 and no computed event after it')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo' AND subscription_id = 'sub_DT7bSeed0003';

SELECT throwIf(sumIf(mrr, snapshot_month = toDate('2024-08-01')) != 6000
            OR sumIf(mrr, snapshot_month = toDate('2024-10-01')) != 0
            OR sumIf(mrr, snapshot_month = toDate('2025-12-01')) != 0,
               'override open zero: customer_mrr_monthly expected 6000 in 2024-08, then 0')
FROM ${build}.customer_mrr_monthly WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0003';

-- Open window of 7000 on sub_DT7bSeed0004 from 2025-11-02 12:00: +2000 expansion; current MRR shows it.
SELECT throwIf(countIf(origin = 'override:ovr_DT7cSeed0003') != 1
            OR sumIf(mrr_delta, origin = 'override:ovr_DT7cSeed0003' AND reason = 'expansion') != 2000
            OR sum(mrr_delta) != 7000,
               'override open positive: expected one expansion +2000 and 7000 in total')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo' AND subscription_id = 'sub_DT7bSeed0004';

SELECT throwIf(countIf(subscription_id = 'sub_DT7bSeed0004' AND (mrr != 7000 OR arr != 84000)) != 0
            OR countIf(subscription_id = 'sub_DT7bSeed0004') != 1
            OR countIf(subscription_id = 'sub_DT7bSeed0002' AND mrr != 0) != 0,
               'override current: subscription_mrr must show 7000 for the open override and 0 after the closed window')
FROM ${build}.subscription_mrr WHERE source_id = 'demo';

-- mrr_daily (source demo): the base seed gives 37000 on 2024-06-14 and 2024-06-16, 37000 on 2024-10-01, 34000 on
-- 2025-12-01; the deleted and the late-fetched clones add 5000 each from 2024-03-14 (events stay, only the
-- cohorts drop the deleted customer). The closed override adds 1000 inside its window, the zero override
-- takes 6000 off from 2024-09-02, the open 7000 override adds 2000 from 2025-11-02.
SELECT throwIf(sumIf(mrr, date = toDate('2024-03-01')) != 30000
            OR sumIf(mrr, date = toDate('2024-06-14')) != 48000
            OR sumIf(mrr, date = toDate('2024-06-16')) != 47000
            OR sumIf(mrr, date = toDate('2024-10-01')) != 41000
            OR sumIf(mrr, date = toDate('2025-12-01')) != 40000,
               'override: mrr_daily expected 30000 (2024-03-01), 48000 inside and 47000 after the closed window, 41000 and 40000 with the open overrides')
FROM ${build}.mrr_daily WHERE source_id = 'demo';

-- Cohort 2024-02 (customers 2 and 5, initial 9000): 13000 in 2024-05 (offset 3) with the override, 12000 without.
SELECT throwIf(sumIf(retained_mrr, period_offset = 3) != 13000, 'override: cohort 2024-02 expected 13000 retained MRR at offset 3')
FROM ${build}.cohort_matrix WHERE source_id = 'demo' AND cohort_month = toDate('2024-02-01');

-- ===== F7b override cutoff, cancellation and balances ===========
-- Source demo3 holds five fix scenarios, each a clone of base customer 4 (yearly, 5000, new 2024-03-14) or
-- customer 5 (monthly, 4000, new 2024-02-18, canceled at 2024-08-18): cus_DT7cFix0001 future start (9000 from
-- 2099), cus_DT7cFix0002 future end (9000 from 2025-12-01 to 2099), cus_DT7cFix0003 canceled with an open
-- override of 6000 from 2024-06-02, cus_DT7cFix0004 and cus_DT7cFix0005 hold the yearly subscription (A, 5000)
-- and the canceled monthly one (B, 4000) of one customer; A is overridden to 12000 and 0 from 2024-05-02.
-- M2: nothing is effective before its time. A future start writes no movement.
SELECT throwIf(countIf(origin != '') != 0,
               'override future start (M2): a movement was written for an override that starts in the future')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo3' AND customer_id = 'cus_DT7cFix0001';

-- M2: a future end writes no movement: the override is still in force, so the subscription is 9000 in the
-- events, in subscription_mrr and in mrr_daily today.
SELECT throwIf(countIf(origin = 'override:ovr_DT7cFix0002') != 1
            OR sumIf(mrr_delta, subscription_id = 'sub_DT7cFix0002y_0004') != 9000,
               'override future end (M2): expected only the start movement and 9000 in the events of the subscription')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo3' AND customer_id = 'cus_DT7cFix0002';

SELECT throwIf(countIf(event_ts > now()) != 0, 'override cutoff (M2): an event lies in the future')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo3';

SELECT throwIf(countIf(subscription_id = 'sub_DT7cFix0002y_0004' AND mrr != 9000) != 0
            OR countIf(subscription_id = 'sub_DT7cFix0002y_0004') != 1,
               'override future end (M2): subscription_mrr must show 9000 for the override in force')
FROM ${build}.subscription_mrr WHERE source_id = 'demo3';

-- M2/M3: the current series equals the current snapshot (the reconciliation of the critical test, per source).
SELECT throwIf((SELECT sumIf(mrr, date = today()) FROM ${build}.mrr_daily WHERE source_id = 'demo3')
            != (SELECT sum(mrr) FROM ${build}.subscription_mrr WHERE source_id = 'demo3'),
               'override: mrr_daily today differs from the sum of subscription_mrr for source demo3')
;

-- M3: an open override outlives the Stripe cancellation: the cancellation movement is not written, the
-- subscription stays at 6000 in the events and in the snapshot (status canceled), and the daily series agrees.
SELECT throwIf(sumIf(mrr_delta, reason = 'churn') != 0
            OR sum(mrr_delta) != 6000
            OR sumIf(mrr_delta, origin = 'override:ovr_DT7cFix0003') != 2000,
               'override across cancellation (M3): expected no churn and 6000 in total (+2000 from the override)')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo3' AND customer_id = 'cus_DT7cFix0003';

SELECT throwIf(countIf(subscription_id = 'sub_DT7cFix0003m_0005' AND mrr = 6000 AND status = 'canceled') != 1,
               'override across cancellation (M3): subscription_mrr must keep the canceled subscription at 6000')
FROM ${build}.subscription_mrr WHERE source_id = 'demo3';

SELECT throwIf((SELECT sumIf(mrr, date = today()) FROM ${build}.mrr_daily WHERE source_id = 'demo3') < 6000,
               'override across cancellation (M3): mrr_daily today lost the override of the canceled subscription')
;

-- M4: A (5000 yearly) is overridden to 12000 from 2024-05-02, B (4000 monthly) cancels at 2024-08-18. The customer
-- goes 16000 -> 12000 at B's cancellation (computed alone it would read 9000 -> 5000), a contraction.
SELECT throwIf(countIf(customer_mrr_before = 16000 AND customer_mrr_after = 12000 AND reason = 'contraction') != 1
            OR countIf(customer_mrr_after = 5000) != 0,
               'override balances (M4): B cancellation expected customer 16000 -> 12000, contraction')
FROM ${build}.subscription_mrr_events
WHERE source_id = 'demo3' AND subscription_id = 'sub_DT7cFix0004m_0005' AND mrr_delta < 0;

-- M4: A is overridden to 0 from 2024-05-02: the override is a contraction (9000 -> 4000), and B's cancellation
-- takes the customer from 4000 to 0, a churn (computed alone it would read 9000 -> 5000, a contraction).
SELECT throwIf(countIf(subscription_id = 'sub_DT7cFix0005y_0004' AND origin = 'override:ovr_DT7cFix0005'
                       AND mrr_delta = -5000 AND reason = 'contraction'
                       AND customer_mrr_before = 9000 AND customer_mrr_after = 4000) != 1
            OR countIf(subscription_id = 'sub_DT7cFix0005m_0005' AND mrr_delta = -4000 AND reason = 'churn'
                       AND customer_mrr_before = 4000 AND customer_mrr_after = 0) != 1,
               'override balances (M4): zero override expected contraction 9000 -> 4000, then B churn 4000 -> 0')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo3' AND customer_id = 'cus_DT7cFix0005';

-- ===== D9 back-to-back override windows (D9 option a, audit F13) ===========================================
-- cus_DT7cFix0006 is a clone of base customer 4 (yearly, 5000). Its subscription has two windows that touch:
-- ovr_DT7cFix0006a 9000 from 2024-05-02 12:00 to 2024-08-02 12:00 and ovr_DT7cFix0006b 12000 from 2024-08-02 12:00
-- to 2024-11-02 12:00 (the rows are loaded b first, so no order of the input is relied on). At the shared instant
-- the earlier window ends before the later one starts: 9000 -> 5000 (contraction -4000), then 5000 -> 12000
-- (expansion +7000). Starting with the later window would read 9000 -> 16000 -> 12000.
SELECT throwIf(
    countIf(origin LIKE 'override:ovr_DT7cFix0006%') != 4
 OR countIf(origin = 'override:ovr_DT7cFix0006a' AND event_ts = toDateTime('2024-05-02 12:00:00', 'UTC')
            AND mrr_delta = 4000 AND reason = 'expansion' AND customer_mrr_before = 5000 AND customer_mrr_after = 9000) != 1
 OR countIf(origin = 'override:ovr_DT7cFix0006a' AND event_ts = toDateTime('2024-08-02 12:00:00', 'UTC')
            AND mrr_delta = -4000 AND reason = 'contraction' AND customer_mrr_before = 9000 AND customer_mrr_after = 5000) != 1
 OR countIf(origin = 'override:ovr_DT7cFix0006b' AND event_ts = toDateTime('2024-08-02 12:00:00', 'UTC')
            AND mrr_delta = 7000 AND reason = 'expansion' AND customer_mrr_before = 5000 AND customer_mrr_after = 12000) != 1
 OR countIf(origin = 'override:ovr_DT7cFix0006b' AND event_ts = toDateTime('2024-11-02 12:00:00', 'UTC')
            AND mrr_delta = -7000 AND reason = 'contraction' AND customer_mrr_before = 12000 AND customer_mrr_after = 5000) != 1
 OR maxIf(line_order, origin = 'override:ovr_DT7cFix0006a' AND event_ts = toDateTime('2024-08-02 12:00:00', 'UTC'))
    >= minIf(line_order, origin = 'override:ovr_DT7cFix0006b' AND event_ts = toDateTime('2024-08-02 12:00:00', 'UTC')),
    'override back-to-back (D9): expected the end of window a (9000 -> 5000) before the start of window b (5000 -> 12000)')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo3' AND customer_id = 'cus_DT7cFix0006';

-- Through the end of the second window (the inferred churn after the last paid period of 2026-03 comes later).
SELECT throwIf(sumIf(mrr_delta, subscription_id = 'sub_DT7cFix0006y_0004' AND event_ts <= toDateTime('2024-11-02 12:00:00', 'UTC')) != 5000,
               'override back-to-back (D9): the subscription must be back at its computed 5000 after both windows')
FROM ${build}.subscription_mrr_events WHERE source_id = 'demo3' AND customer_id = 'cus_DT7cFix0006';
