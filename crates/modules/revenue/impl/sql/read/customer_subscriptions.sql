-- A customer's subscriptions with their items. Parameters: source, customer. Placeholder: ${build}.
SELECT
    CAST(s.subscription_id AS String) AS subscription_id,
    CAST(s.status AS String) AS status,
    CAST(s.mrr AS Int64) AS mrr,
    CAST(s.quantity AS Int64) AS seats,
    CAST(s.paid_seats AS Int64) AS paid_seats,
    CAST(s.free_seats AS Int64) AS free_seats,
    CAST(i.product_name AS String) AS product,
    CAST(i.recurring_interval AS String) AS item_interval,
    CAST(i.quantity AS Int64) AS item_quantity,
    CAST(i.unit_amount AS Int64) AS unit_amount,
    CAST(i.item_kind AS String) AS item_kind,
    CAST(i.item_id != '' AS UInt8) AS has_item
FROM ${build}.subscription_mrr AS s
LEFT JOIN ${build}.subscription_item_classified AS i
    ON i.source_id = s.source_id AND i.subscription_id = s.subscription_id
WHERE s.source_id = {source:String} AND s.customer_id = {customer:String}
ORDER BY s.subscription_created_at DESC, s.subscription_id, i.item_id
