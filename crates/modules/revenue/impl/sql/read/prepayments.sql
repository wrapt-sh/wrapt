-- Paid annual and quarterly invoices of a period. Parameters: source, from, to. Placeholders:
-- ${build}, ${plan}.
SELECT
    CAST(toDate(l.invoice_created_ts, {tz:String}) AS String) AS date,
    CAST(l.source_id AS String) AS source_key,
    CAST(l.customer_id AS String) AS customer_id,
    CAST(ifNull(c.customer_name, '') AS String) AS customer_name,
    CAST(ifNull(c.email, '') AS String) AS email,
    CAST(ifNull(max(p.plan), '') AS String) AS plan,
    CAST(if(any(l.line_recurring_interval) = 'year' OR (any(l.line_recurring_interval) = 'month' AND any(l.line_recurring_interval_count) = 12), 'year', 'quarter') AS String) AS billing_interval,
    CAST(sum(l.amount) AS Int64) AS amount
FROM ${build}.stg_stripe__invoice_lines AS l
LEFT JOIN ${build}.customer_snapshot AS c ON c.source_id = l.source_id AND c.customer_id = l.customer_id
LEFT JOIN (${plan}) AS p ON p.source_id = l.source_id AND p.subscription_id = l.subscription_id
WHERE ({source:String} = 'all' OR l.source_id = {source:String}) AND l.invoice_status = 'paid' AND l.line_type = 'subscription'
    AND (l.line_recurring_interval = 'year' OR l.line_recurring_interval_count >= 3)
    AND toDate(l.invoice_created_ts, {tz:String}) >= {from:Date} AND toDate(l.invoice_created_ts, {tz:String}) <= {to:Date}
GROUP BY l.source_id, l.customer_id, l.invoice_id, c.customer_name, c.email, toDate(l.invoice_created_ts, {tz:String})
ORDER BY toDate(l.invoice_created_ts, {tz:String}) DESC, l.invoice_id
LIMIT 500
