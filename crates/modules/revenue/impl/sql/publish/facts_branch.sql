-- One build database's branch of account_revenue_facts (plan DT7c D13). Placeholders: ${build}
-- (the build database), ${build_number}, ${revenue_dict}, ${revenue_api}. One row per movement of
-- subscription_mrr_events with a customer-level kind and a non-zero change (or a churn). The
-- account and company come from the dictionary at query time (company_ref is the CRM company UUID, ADR-0075 section 5), so a corrected link shows within the
-- dictionary's lifetime without a rebuild. Columns and types equal the typed placeholder views of
-- the revenue_api migration.
SELECT
    CAST(e.source_id AS String) AS source_id,
    CAST(e.customer_id AS String) AS stripe_customer_id,
    CAST(dictGetOrDefault('${revenue_dict}.customer_links_dict', 'account_ref', (e.source_id, e.customer_id), '') AS String) AS account_ref,
    CAST(dictGetOrDefault('${revenue_dict}.customer_links_dict', 'company_id', (e.source_id, e.customer_id), '') AS String) AS company_ref,
    CAST(toTimeZone(e.event_ts, 'UTC') AS DateTime('UTC')) AS event_ts,
    CAST(e.reason AS Enum8('new' = 1, 'expansion' = 2, 'contraction' = 3, 'churn' = 4, 'reactivation' = 5)) AS kind,
    CAST(e.mrr_delta AS Int64) AS mrr_delta_cents,
    CAST(e.customer_mrr_after AS Int64) AS mrr_after_cents,
    CAST(multiIf(
        p.line_interval = 'year' OR (p.line_interval = 'month' AND p.line_interval_count = 12), 'year',
        p.line_interval = 'month' AND p.line_interval_count = 3, 'quarter',
        p.line_interval = '' AND p.item_interval = 'year', 'year',
        'month') AS LowCardinality(String)) AS billing_interval,
    CAST(if(p.plan_key != '', p.plan_key, p.line_price_id) AS LowCardinality(String)) AS plan_key,
    CAST(if(s.currency != '', s.currency, p.line_currency) AS LowCardinality(String)) AS currency,
    CAST(e.reason = 'churn' AND e.state_kind = 'terminal_zero_state' AND s.status NOT IN ('', 'canceled') AS UInt8) AS inferred
FROM ${build}.subscription_mrr_events AS e
LEFT JOIN ${build}.subscription_mrr AS s
    ON s.source_id = e.source_id AND s.subscription_id = e.subscription_id
LEFT JOIN
(
    SELECT
        l.source_id AS source_id,
        l.subscription_id AS subscription_id,
        l.line_interval AS line_interval,
        l.line_interval_count AS line_interval_count,
        l.line_price_id AS line_price_id,
        l.line_currency AS line_currency,
        i.plan_key AS plan_key,
        i.item_interval AS item_interval
    FROM
    (
        -- The latest recurring invoice line of the subscription: its price, interval and currency.
        SELECT
            source_id,
            subscription_id,
            argMax(line_recurring_interval, period_end) AS line_interval,
            argMax(line_recurring_interval_count, period_end) AS line_interval_count,
            argMax(ifNull(price_id, ''), period_end) AS line_price_id,
            argMax(currency, period_end) AS line_currency
        FROM ${build}.stg_stripe__invoice_lines
        WHERE subscription_id != '' AND line_type = 'subscription'
        GROUP BY source_id, subscription_id
    ) AS l
    LEFT JOIN
    (
        -- The subscription's most valuable current item: the product name and recurring interval.
        SELECT
            source_id,
            subscription_id,
            argMax(product_name, (unit_amount * quantity, price_id)) AS plan_key,
            argMax(recurring_interval, (unit_amount * quantity, price_id)) AS item_interval
        FROM ${build}.subscription_item_classified
        GROUP BY source_id, subscription_id
    ) AS i
        ON i.source_id = l.source_id AND i.subscription_id = l.subscription_id
) AS p
    ON p.source_id = e.source_id AND p.subscription_id = e.subscription_id
WHERE e.reason IN ('new', 'expansion', 'contraction', 'churn', 'reactivation')
    AND (e.mrr_delta != 0 OR e.reason = 'churn')
    AND ${build_number} = (SELECT argMax(build, generation) FROM ${revenue_api}.publication)
