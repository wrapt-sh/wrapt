-- A customer's payments (kind 'payment') and refunds (kind 'refund'), newest first. Parameters:
-- source, customer. Placeholder: ${build}.
SELECT
    CAST(formatDateTime(event_ts, '%Y-%m-%dT%H:%i:%SZ', 'UTC') AS String) AS at,
    CAST(if(event_type = 'refund', 'refund', 'payment') AS String) AS kind,
    CAST(description AS String) AS description,
    CAST(amount AS Int64) AS amount,
    CAST(currency AS String) AS currency
FROM ${build}.customer_activity
WHERE source_id = {source:String} AND customer_id = {customer:String}
    AND event_type IN ('invoice_paid', 'invoice_payment_failed', 'refund')
ORDER BY event_ts DESC
LIMIT 200
