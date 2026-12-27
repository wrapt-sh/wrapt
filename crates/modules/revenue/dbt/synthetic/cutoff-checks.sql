-- Frozen inputs (plan 2026-10-28-dt7c-revenue, D11 and F6b): `run.sh cutoff` builds the scenario seed into
-- ${DBT_BUILD_SCHEMA}_cut with raw_cutoff 2026-01-01 and runs these against it. Rows fetched after the
-- cutoff (customer cus_DT7cSeed0004 and the rename of cus_DT7bSeed0001, both fetched in 2026-06) appear
-- in no model; rows before it do.

SELECT throwIf(count() != 0, 'cutoff: the customer fetched after the cutoff is in stg_stripe__customers')
FROM ${build}.stg_stripe__customers WHERE customer_id = 'cus_DT7cSeed0004';

SELECT throwIf(count() != 1, 'cutoff: the rename fetched after the cutoff must not apply; expected the old name')
FROM ${build}.stg_stripe__customers WHERE customer_id = 'cus_DT7bSeed0001' AND customer_name = 'Quill Harbor Studio';

SELECT throwIf(
    (SELECT count() FROM ${build}.stg_stripe__invoices WHERE customer_id = 'cus_DT7cSeed0004') != 0
 OR (SELECT count() FROM ${build}.stg_stripe__subscriptions WHERE customer_id = 'cus_DT7cSeed0004') != 0
 OR (SELECT count() FROM ${build}.stg_stripe__invoice_lines WHERE customer_id = 'cus_DT7cSeed0004') != 0
 OR (SELECT count() FROM ${build}.subscription_mrr_events WHERE customer_id = 'cus_DT7cSeed0004') != 0
 OR (SELECT count() FROM ${build}.customer_mrr_monthly WHERE customer_id = 'cus_DT7cSeed0004') != 0
 OR (SELECT count() FROM ${build}.customer_activity WHERE customer_id = 'cus_DT7cSeed0004') != 0
 OR (SELECT count() FROM ${build}.subscription_events WHERE customer_id = 'cus_DT7cSeed0004') != 0,
    'cutoff: rows fetched after the cutoff reach a staging model or a mart');

-- Earlier rows are still there: the 9 customers of the base seed with MRR history.
SELECT throwIf(sum(cohort_size) != 9, 'cutoff: expected the 9 customers fetched before the cutoff in the cohorts')
FROM ${build}.cohort_matrix_yearly WHERE source_id = 'demo' AND period_offset = 0;
