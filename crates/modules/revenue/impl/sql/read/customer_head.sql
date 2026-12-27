-- One customer (the list's row). Parameters: source, customer. Placeholders: ${build}, ${plan}.
SELECT
    CAST(c.source_id AS String) AS source_key,
    CAST(c.customer_id AS String) AS customer_id,
    CAST(c.customer_name AS String) AS customer_name,
    CAST(c.email AS String) AS email,
    CAST(c.current_mrr AS Int64) AS mrr,
    CAST(c.total_quantity AS Int64) AS seats,
    CAST(c.currency AS String) AS currency,
    CAST(multiIf(c.current_mrr = 0, 'churned', pd.past_due = 1, 'past_due', 'paying') AS String) AS status,
    CAST(ifNull(pl.plan, '') AS String) AS plan,
    CAST(ifNull(pl.billing_interval, '') AS String) AS billing_interval,
    CAST(if(fp.first_paid = toDateTime(0), '', toString(toDate(fp.first_paid))) AS String) AS paying_since,
    CAST(if(fp.first_paid = toDateTime(0), '', toString(toStartOfMonth(fp.first_paid))) AS String) AS cohort,
    CAST(1 AS Int64) AS total
FROM ${build}.customer_snapshot AS c
LEFT JOIN
(
    SELECT source_id, customer_id, min(event_ts) AS first_paid
    FROM ${build}.subscription_mrr_events
    WHERE reason IN ('new', 'reactivation', 'expansion', 'contraction', 'churn')
    GROUP BY source_id, customer_id
) AS fp
    ON fp.source_id = c.source_id AND fp.customer_id = c.customer_id
LEFT JOIN
(
    SELECT source_id, customer_id, 1 AS past_due
    FROM ${build}.subscription_mrr
    WHERE status = 'past_due' AND mrr > 0
    GROUP BY source_id, customer_id
) AS pd
    ON pd.source_id = c.source_id AND pd.customer_id = c.customer_id
LEFT JOIN
(
    SELECT s.source_id AS source_id, s.customer_id AS customer_id,
        argMax(p.plan, s.mrr) AS plan, argMax(p.billing_interval, s.mrr) AS billing_interval
    FROM ${build}.subscription_mrr AS s
    LEFT JOIN (${plan}) AS p ON p.source_id = s.source_id AND p.subscription_id = s.subscription_id
    GROUP BY s.source_id, s.customer_id
) AS pl
    ON pl.source_id = c.source_id AND pl.customer_id = c.customer_id
WHERE c.source_id = {source:String} AND c.customer_id = {customer:String}
