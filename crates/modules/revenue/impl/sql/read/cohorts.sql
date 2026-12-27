-- Retention matrix of one cohort period. Parameters: source. Placeholders: ${build}, ${cohort_table}
-- (cohort_matrix, cohort_matrix_weekly, cohort_matrix_quarterly or cohort_matrix_yearly). The
-- percentages are recomputed from the sums so that `source=all` is exact.
SELECT
    CAST(cohort_month AS String) AS cohort,
    CAST(period_offset AS Int64) AS period_offset,
    CAST(sum(cohort_size) AS Int64) AS cohort_size,
    CAST(sum(initial_mrr) AS Int64) AS initial_mrr,
    CAST(sum(retained_customers) AS Int64) AS retained_customers,
    CAST(sum(retained_mrr) AS Int64) AS retained_mrr
FROM ${build}.${cohort_table}
WHERE {source:String} = 'all' OR source_id = {source:String}
GROUP BY cohort_month, period_offset
ORDER BY cohort_month, period_offset
