-- Fragment ${plan}: per subscription its billing interval, plan (product) name and currency, from
-- the latest recurring invoice line and the most valuable current item (the same rule as the
-- published facts view, publish/facts_branch.sql). Placeholder: ${build}.
SELECT
    l.source_id AS source_id,
    l.subscription_id AS subscription_id,
    multiIf(
        l.line_interval = 'year' OR (l.line_interval = 'month' AND l.line_interval_count = 12), 'year',
        l.line_interval = 'month' AND l.line_interval_count = 3, 'quarter',
        l.line_interval = '' AND i.item_interval = 'year', 'year',
        'month') AS billing_interval,
    ifNull(i.plan_key, '') AS plan,
    l.line_currency AS line_currency
FROM
(
    SELECT
        source_id,
        subscription_id,
        argMax(line_recurring_interval, period_end) AS line_interval,
        argMax(line_recurring_interval_count, period_end) AS line_interval_count,
        argMax(currency, period_end) AS line_currency
    FROM ${build}.stg_stripe__invoice_lines
    WHERE subscription_id != '' AND line_type = 'subscription'
    GROUP BY source_id, subscription_id
) AS l
LEFT JOIN
(
    SELECT
        source_id,
        subscription_id,
        argMax(product_name, (unit_amount * quantity, price_id)) AS plan_key,
        argMax(recurring_interval, (unit_amount * quantity, price_id)) AS item_interval
    FROM ${build}.subscription_item_classified
    GROUP BY source_id, subscription_id
) AS i
    ON i.source_id = l.source_id AND i.subscription_id = l.subscription_id
