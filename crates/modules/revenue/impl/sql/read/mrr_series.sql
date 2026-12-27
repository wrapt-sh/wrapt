-- MRR at the end of each bucket. Parameters: source, from, to, granularity (day|week|month|quarter|year).
-- Placeholder: ${build}.
SELECT
    CAST(period AS String) AS period,
    CAST(sum(end_mrr) AS Int64) AS mrr
FROM
(
    SELECT
        source_id, currency,
        multiIf({granularity:String} = 'day', date, {granularity:String} = 'week', toStartOfWeek(date, 1),
            {granularity:String} = 'month', toStartOfMonth(date), {granularity:String} = 'quarter', toStartOfQuarter(date),
            toStartOfYear(date)) AS period,
        argMax(mrr, date) AS end_mrr
    FROM ${build}.mrr_daily
    WHERE ({source:String} = 'all' OR source_id = {source:String}) AND date >= {from:Date} AND date <= {to:Date}
    GROUP BY source_id, currency, period
)
GROUP BY period
ORDER BY period
