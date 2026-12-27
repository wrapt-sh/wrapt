-- Metered revenue per day and plan key, paid versus open. Parameters: source, from, to.
-- Placeholder: ${build}.
SELECT
    CAST(m.date AS String) AS date,
    CAST(m.plan_key AS String) AS plan_key,
    CAST(any(m.product_name) AS String) AS product_name,
    CAST(sum(m.paid_amount_cents) AS Int64) AS paid,
    CAST(sum(m.open_amount_cents) AS Int64) AS open,
    CAST(sum(m.line_count) AS Int64) AS line_count
FROM ${build}.metered_revenue_daily AS m
WHERE ({source:String} = 'all' OR m.source_id = {source:String}) AND m.date >= {from:Date} AND m.date <= {to:Date}
GROUP BY m.date, m.plan_key
ORDER BY m.date, m.plan_key
