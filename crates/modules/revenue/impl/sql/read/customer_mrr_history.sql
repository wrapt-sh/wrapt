-- A customer's MRR at each month. Parameters: source, customer. Placeholder: ${build}.
SELECT CAST(snapshot_month AS String) AS period, CAST(mrr AS Int64) AS mrr
FROM ${build}.customer_mrr_monthly
WHERE source_id = {source:String} AND customer_id = {customer:String}
ORDER BY snapshot_month
