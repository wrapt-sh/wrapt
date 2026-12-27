-- Churn per bucket: the movements (positive amounts) and the MRR at the start of the bucket
-- (end of bucket minus the bucket's net movement). Parameters: source, from, to, granularity.
-- Placeholder: ${build}.
SELECT
    CAST(period AS String) AS period,
    CAST(sum(end_mrr - net) AS Int64) AS start_mrr,
    CAST(sum(churn) AS Int64) AS churn,
    CAST(sum(contraction) AS Int64) AS contraction,
    CAST(sum(expansion) AS Int64) AS expansion,
    CAST(sum(reactivation) AS Int64) AS reactivation,
    CAST(any(churned) AS Int64) AS churned_customers
FROM
(
    SELECT
        source_id, currency,
        multiIf({granularity:String} = 'day', date, {granularity:String} = 'week', toStartOfWeek(date, 1),
            {granularity:String} = 'month', toStartOfMonth(date), {granularity:String} = 'quarter', toStartOfQuarter(date),
            toStartOfYear(date)) AS period,
        argMax(mrr, date) AS end_mrr,
        sum(new_mrr + expansion_mrr + reactivation_mrr - contraction_mrr - churn_mrr) AS net,
        sum(churn_mrr) AS churn, sum(contraction_mrr) AS contraction,
        sum(expansion_mrr) AS expansion, sum(reactivation_mrr) AS reactivation
    FROM ${build}.mrr_daily
    WHERE ({source:String} = 'all' OR source_id = {source:String}) AND date >= {from:Date} AND date <= {to:Date}
    GROUP BY source_id, currency, period
) AS m
LEFT JOIN
(
    SELECT
        multiIf({granularity:String} = 'day', toDate(event_ts, {tz:String}), {granularity:String} = 'week', toStartOfWeek(toDate(event_ts, {tz:String}), 1),
            {granularity:String} = 'month', toStartOfMonth(toDate(event_ts, {tz:String})), {granularity:String} = 'quarter', toStartOfQuarter(toDate(event_ts, {tz:String})),
            toStartOfYear(toDate(event_ts, {tz:String}))) AS period,
        uniqExact(source_id, customer_id) AS churned
    FROM ${build}.subscription_mrr_events
    WHERE ({source:String} = 'all' OR source_id = {source:String}) AND reason = 'churn' AND customer_mrr_after = 0
        AND toDate(event_ts, {tz:String}) >= {from:Date} AND toDate(event_ts, {tz:String}) <= {to:Date}
    GROUP BY period
) AS c USING (period)
GROUP BY period
ORDER BY period
