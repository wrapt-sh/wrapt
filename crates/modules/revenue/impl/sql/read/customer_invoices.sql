-- A customer's invoices, newest first. Parameters: source, customer. Placeholder: ${build}.
SELECT
    CAST(invoice_id AS String) AS invoice_id,
    CAST(toDate(max(invoice_created_ts)) AS String) AS date,
    CAST(any(invoice_status) AS String) AS status,
    CAST(max(invoice_amount_paid) AS Int64) AS amount_paid,
    CAST(any(currency) AS String) AS currency
FROM ${build}.stg_stripe__invoice_lines
WHERE source_id = {source:String} AND customer_id = {customer:String}
GROUP BY invoice_id
ORDER BY max(invoice_created_ts) DESC, invoice_id
LIMIT 200
