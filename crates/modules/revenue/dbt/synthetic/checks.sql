-- Scenario checks for the synthetic seed (see README.md). `run.sh check` replaces ${build} with the
-- build schema and runs each statement on its own; a failing check throws with its message.
-- Only date-robust facts: movements up to 2025-10, MRR in closed months, non-empty marts.
-- Months are reporting-timezone months (the session timezone is the build's).

-- ===== every enabled mart was built ======================================================
SELECT throwIf(count() != 20, 'build: expected 20 mart tables in the build schema')
FROM system.tables
WHERE database = '${build}' AND engine LIKE '%MergeTree%'
  AND name IN ('subscription_events', 'customer_mrr_monthly', 'cashflow_daily', 'subscription_item_classified',
               'subscription_mrr', 'subscription_mrr_events', 'subscription_mrr_base_events',
               'subscription_mrr_line_replay_events', 'subscription_mrr_item_canonical_map',
               'subscription_mrr_nonpaid_recurring_candidates', 'subscription_seat_summary', 'customer_snapshot',
               'customer_activity', 'mrr_daily', 'metered_revenue_daily', 'cohort_matrix', 'cohort_matrix_weekly',
               'cohort_matrix_quarterly', 'cohort_matrix_yearly', 'stg_stripe__manual_mrr_items');

-- ===== marts the scenarios touch are not empty ===========================================
SELECT throwIf(count() = 0, 'marts: subscription_events is empty') FROM ${build}.subscription_events;
SELECT throwIf(count() = 0, 'marts: customer_mrr_monthly is empty') FROM ${build}.customer_mrr_monthly;
SELECT throwIf(count() = 0, 'marts: cashflow_daily is empty') FROM ${build}.cashflow_daily;
SELECT throwIf(count() = 0, 'marts: subscription_item_classified is empty') FROM ${build}.subscription_item_classified;

-- ===== 1 monthly seat plan, support add-on at the September renewal =====================
SELECT throwIf(sumIf(mrr_delta, movement_type = 'new_business' AND toStartOfMonth(event_ts) = toDate('2024-01-01')) != 5000,
               '1 new: expected new_business +5000 in 2024-01')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0001';

SELECT throwIf(sumIf(mrr_delta, movement_type = 'expansion' AND toStartOfMonth(event_ts) = toDate('2024-09-01')) != 2000,
               '1 expansion: expected expansion +2000 in 2024-09 (the add-on)')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0001';

SELECT throwIf(countIf(movement_type NOT IN ('new_business', 'expansion') AND event_ts < toDateTime('2025-11-01')) != 0,
               '1 steady: only the new and the add-on expansion are expected before 2025-11')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0001';

SELECT throwIf(sumIf(mrr, snapshot_month = toDate('2024-06-01')) != 5000 OR sumIf(mrr, snapshot_month = toDate('2024-12-01')) != 7000,
               '1 mrr: expected 5000 in 2024-06 and 7000 in 2024-12')
FROM ${build}.customer_mrr_monthly WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0001';

-- ===== 2 mid-cycle expansion with proration lines ========================================
SELECT throwIf(sumIf(mrr_delta, movement_type = 'new_business' AND toStartOfMonth(event_ts) = toDate('2024-02-01')) != 5000,
               '2 new: expected new_business +5000 in 2024-02')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0002';

SELECT throwIf(sumIf(mrr_delta, movement_type = 'expansion' AND toStartOfMonth(event_ts) = toDate('2024-04-01')) != 3000,
               '2 expansion: expected expansion +3000 in 2024-04')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0002';

SELECT throwIf(sumIf(mrr, snapshot_month = toDate('2024-06-01')) != 8000, '2 mrr: expected 8000 in 2024-06')
FROM ${build}.customer_mrr_monthly WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0002';

-- ===== 3 contraction at renewal (embedded invoice lines) =================================
SELECT throwIf(sumIf(mrr_delta, movement_type = 'new_business' AND toStartOfMonth(event_ts) = toDate('2024-01-01')) != 10000,
               '3 new: expected new_business +10000 in 2024-01')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0003';

SELECT throwIf(sumIf(mrr_delta, movement_type = 'contraction' AND toStartOfMonth(event_ts) = toDate('2024-07-01')) != -4000,
               '3 contraction: expected contraction -4000 in 2024-07')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0003';

SELECT throwIf(sumIf(mrr, snapshot_month = toDate('2024-12-01')) != 6000, '3 mrr: expected 6000 in 2024-12')
FROM ${build}.customer_mrr_monthly WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0003';

-- ===== 4 annual plan =====================================================================
SELECT throwIf(sumIf(mrr_delta, movement_type = 'new_business' AND toStartOfMonth(event_ts) = toDate('2024-03-01')) != 5000,
               '4 new: expected new_business +5000 in 2024-03')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0004';

SELECT throwIf(countIf(movement_type = 'churn' AND event_ts < toDateTime('2025-11-01')) != 0,
               '4 steady: no churn expected before 2025-11')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0004';

SELECT throwIf(sumIf(mrr, snapshot_month = toDate('2024-06-01')) != 5000
            OR sumIf(mrr, snapshot_month = toDate('2025-06-01')) != 5000, '4 mrr: expected 5000 in 2024-06 and 2025-06')
FROM ${build}.customer_mrr_monthly WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0004';

-- ===== 5 cancel at period end ============================================================
SELECT throwIf(sumIf(mrr_delta, movement_type = 'new_business' AND toStartOfMonth(event_ts) = toDate('2024-02-01')) != 4000,
               '5 new: expected new_business +4000 in 2024-02')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0005';

SELECT throwIf(sumIf(mrr_delta, movement_type = 'churn' AND toStartOfMonth(event_ts) = toDate('2024-08-01')) != -4000,
               '5 churn: expected churn -4000 in 2024-08')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0005';

-- Churn timing (PRD-09 §5.3; decision record 2026-Q2-churn-timing): churn falls in the month of the
-- first missed billing. The base stream computes it as toStartOfMonth(invoice period_end + 1 interval)
-- (Stripe's period on a cycle invoice is the period just ended); the default invoice-line replay stream
-- reaches the same month from the line's service-period end. Both streams must agree.
SELECT throwIf(
    (SELECT toStartOfMonth(min(event_ts)) FROM ${build}.subscription_events
      WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0005' AND movement_type = 'churn')
    != (SELECT toStartOfMonth(min(event_ts)) FROM ${build}.subscription_mrr_base_events
      WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0005' AND reason = 'churn'),
    '5 churn timing: the final stream and the base stream disagree on the churn month');

SELECT throwIf(sumIf(mrr, snapshot_month = toDate('2024-12-01')) != 0 OR countIf(snapshot_month = toDate('2024-12-01')) = 0,
               '5 mrr: expected a 2024-12 row with MRR 0')
FROM ${build}.customer_mrr_monthly WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0005';

-- ===== 6 revenue-stopped churn ===========================================================
SELECT throwIf(sumIf(mrr_delta, movement_type = 'new_business' AND toStartOfMonth(event_ts) = toDate('2024-04-01')) != 3000,
               '6 new: expected new_business +3000 in 2024-04')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0006';

SELECT throwIf(sumIf(mrr_delta, movement_type = 'churn' AND toStartOfMonth(event_ts) = toDate('2024-10-01')) != -3000,
               '6 churn: expected inferred churn -3000 in 2024-10')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0006';

SELECT throwIf(sumIf(mrr, snapshot_month = toDate('2024-12-01')) != 0 OR countIf(snapshot_month = toDate('2024-12-01')) = 0,
               '6 mrr: expected a 2024-12 row with MRR 0')
FROM ${build}.customer_mrr_monthly WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0006';

-- ===== 7 reactivation after churn ========================================================
SELECT throwIf(sumIf(mrr_delta, movement_type = 'new_business' AND toStartOfMonth(event_ts) = toDate('2024-01-01')) != 6000,
               '7 new: expected new_business +6000 in 2024-01')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0007';

SELECT throwIf(sumIf(mrr_delta, movement_type = 'churn' AND toStartOfMonth(event_ts) = toDate('2024-05-01')) != -6000,
               '7 churn: expected churn -6000 in 2024-05')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0007';

SELECT throwIf(sumIf(mrr_delta, movement_type = 'reactivation' AND toStartOfMonth(event_ts) = toDate('2024-09-01')) != 6000,
               '7 reactivation: expected reactivation +6000 in 2024-09')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0007';

SELECT throwIf(sumIf(mrr, snapshot_month = toDate('2024-07-01')) != 0 OR sumIf(mrr, snapshot_month = toDate('2024-12-01')) != 6000,
               '7 mrr: expected 0 in 2024-07 and 6000 in 2024-12')
FROM ${build}.customer_mrr_monthly WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0007';

-- ===== 8 refund, tax and balance transactions (cash flow) ================================
SELECT throwIf(sumIf(mrr_delta, movement_type = 'new_business' AND toStartOfMonth(event_ts) = toDate('2024-05-01')) != 2000,
               '8 new: expected new_business +2000 in 2024-05')
FROM ${build}.subscription_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0008';

SELECT throwIf(sumIf(refunds, date = toDate('2024-08-20')) != 500, '8 refund: expected refunds 500 on 2024-08-20')
FROM ${build}.cashflow_daily WHERE source_id = 'demo';

SELECT throwIf(sumIf(balance, date >= toDate('2024-09-01') AND date < toDate('2024-10-01')) != -1500,
               '8 balance: expected adjustments -1500 in 2024-09 (the payout is excluded)')
FROM ${build}.cashflow_daily WHERE source_id = 'demo';

SELECT throwIf(sumIf(gross_subscription_cash, date = toDate('2024-05-11')) != 2200
            OR sumIf(taxes, date = toDate('2024-05-11')) != 200
            OR sumIf(transaction_fees, date = toDate('2024-05-11')) <= 0,
               '8 cash: expected subscription cash 2200, taxes 200 and fees on 2024-05-11')
FROM ${build}.cashflow_daily WHERE source_id = 'demo';

SELECT throwIf(sumIf(mrr, snapshot_month = toDate('2024-12-01')) != 2000, '8 mrr: expected 2000 in 2024-12')
FROM ${build}.customer_mrr_monthly WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0008';

-- ===== 9 100 percent discount: zero MRR ==================================================
SELECT throwIf(countIf(total = 0 AND status = 'paid') < 12, '9 invoices: expected at least 12 paid zero-total invoices')
FROM ${build}.stg_stripe__invoices WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0009';

SELECT throwIf(count() = 0 OR max(mrr) > 0, '9 mrr: a fully discounted customer must have rows and zero MRR in every month')
FROM ${build}.customer_mrr_monthly WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0009';

-- ===== 10 manual recurring invoice, no subscription ======================================
-- With the shipped replay event source (mrr_event_source = invoice_line_replay) the manual
-- invoices reach stg_stripe__manual_mrr_items and the base event stream, not the customer marts.
SELECT throwIf(count() != 2 OR min(monthly_mrr_cents) != 10000 OR max(monthly_mrr_cents) != 10000 OR uniqExact(virtual_sub_id) != 1,
               '10 manual items: expected two paid manual invoices of one virtual subscription at MRR 10000')
FROM ${build}.stg_stripe__manual_mrr_items WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0010';

SELECT throwIf(sumIf(mrr_delta, reason = 'new' AND toStartOfMonth(event_ts) = toDate('2024-03-01')) != 10000,
               '10 new: expected a new event +10000 in 2024-03 for the virtual manual subscription')
FROM ${build}.subscription_mrr_base_events WHERE source_id = 'demo' AND customer_id = 'cus_DT7bSeed0010';

SELECT throwIf(sumIf(non_recurring_cash, date = toDate('2024-03-19')) != 120000,
               '10 cash: expected non-recurring cash 120000 on 2024-03-19')
FROM ${build}.cashflow_daily WHERE source_id = 'demo';

-- ===== classification: seat settings and price overrides =================================
SELECT throwIf(countIf(item_kind = 'other' AND seat_category = 'Add-ons') = 0 OR countIf(price_id = 'price_DT7bSeed0004' AND item_kind != 'other') != 0,
               'classification: the price override must make price_DT7bSeed0004 kind other, category Add-ons')
FROM ${build}.subscription_item_classified WHERE source_id = 'demo' AND price_id = 'price_DT7bSeed0004';

SELECT throwIf(countIf(seat_category = 'Team') = 0 OR countIf(seat_category != 'Team') != 0,
               'classification: the seat setting (key tier) must give the seat price the category Team')
FROM ${build}.subscription_item_classified WHERE source_id = 'demo' AND price_id = 'price_DT7bSeed0001';

SELECT throwIf(countIf(item_kind = 'free_seat' AND is_unlimited = 1) = 0 OR countIf(is_unlimited != 1) != 0,
               'classification: 100 free viewers with threshold 50 must be a free seat, unlimited')
FROM ${build}.subscription_item_classified WHERE source_id = 'demo' AND price_id = 'price_DT7bSeed0005';
