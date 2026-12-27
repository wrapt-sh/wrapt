-- The tiles of the Overview (PRD-09 section 5.3). Parameters: source (key or 'all'), from, to
-- (inclusive days). One row; MRR at the end of `to`, MRR at the end of the day before `from`, the
-- period's movements from mrr_daily (contraction and churn are positive there), customers that
-- churned. Placeholder: ${build}.
WITH
cur AS
(
    SELECT source_id, currency,
        argMax(mrr, date) AS mrr, argMax(active_customers, date) AS customers,
        argMax(active_subscriptions, date) AS subscriptions, argMax(total_quantity, date) AS seats
    FROM ${build}.mrr_daily
    WHERE ({source:String} = 'all' OR source_id = {source:String}) AND date <= {to:Date}
    GROUP BY source_id, currency
),
prev AS
(
    SELECT source_id, currency, argMax(mrr, date) AS mrr
    FROM ${build}.mrr_daily
    WHERE ({source:String} = 'all' OR source_id = {source:String}) AND date < {from:Date}
    GROUP BY source_id, currency
),
mv AS
(
    SELECT sum(new_mrr) AS new_mrr, sum(expansion_mrr) AS expansion_mrr, sum(contraction_mrr) AS contraction_mrr,
        sum(churn_mrr) AS churn_mrr, sum(reactivation_mrr) AS reactivation_mrr
    FROM ${build}.mrr_daily
    WHERE ({source:String} = 'all' OR source_id = {source:String}) AND date >= {from:Date} AND date <= {to:Date}
)
SELECT
    CAST((SELECT sum(mrr) FROM cur) AS Int64) AS mrr,
    CAST((SELECT sum(mrr) FROM prev) AS Int64) AS previous_mrr,
    CAST((SELECT sum(customers) FROM cur) AS Int64) AS customers,
    CAST((SELECT sum(subscriptions) FROM cur) AS Int64) AS subscriptions,
    CAST((SELECT sum(seats) FROM cur) AS Int64) AS seats,
    CAST((SELECT new_mrr FROM mv) AS Int64) AS new_mrr,
    CAST((SELECT expansion_mrr FROM mv) AS Int64) AS expansion_mrr,
    CAST((SELECT reactivation_mrr FROM mv) AS Int64) AS reactivation_mrr,
    CAST((SELECT contraction_mrr FROM mv) AS Int64) AS contraction_mrr,
    CAST((SELECT churn_mrr FROM mv) AS Int64) AS churn_mrr,
    CAST((SELECT uniqExact(source_id, customer_id) FROM ${build}.subscription_mrr_events
          WHERE ({source:String} = 'all' OR source_id = {source:String}) AND reason = 'churn' AND customer_mrr_after = 0
              AND toDate(event_ts, {tz:String}) >= {from:Date} AND toDate(event_ts, {tz:String}) <= {to:Date}) AS Int64) AS churned_customers
