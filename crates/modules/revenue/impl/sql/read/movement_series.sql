-- Movements per bucket by type (positive amounts; the service signs contraction and churn).
-- Parameters: source, from, to, granularity. Placeholder: ${build}.
SELECT
    CAST(multiIf({granularity:String} = 'day', date, {granularity:String} = 'week', toStartOfWeek(date, 1),
        {granularity:String} = 'month', toStartOfMonth(date), {granularity:String} = 'quarter', toStartOfQuarter(date),
        toStartOfYear(date)) AS String) AS period,
    CAST(sum(new_mrr) AS Int64) AS new_mrr,
    CAST(sum(expansion_mrr) AS Int64) AS expansion_mrr,
    CAST(sum(reactivation_mrr) AS Int64) AS reactivation_mrr,
    CAST(sum(contraction_mrr) AS Int64) AS contraction_mrr,
    CAST(sum(churn_mrr) AS Int64) AS churn_mrr
FROM ${build}.mrr_daily
WHERE ({source:String} = 'all' OR source_id = {source:String}) AND date >= {from:Date} AND date <= {to:Date}
GROUP BY period
ORDER BY period
