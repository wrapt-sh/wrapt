-- The customer-level movements of one build database, for the movement ledger (plan DT7c D14).
-- Placeholder: ${build}. The same rows as account_revenue_facts (facts_branch.sql: same source,
-- same filter, same joins) plus the subscription, the cause of the movement (`origin`) and the
-- customer's MRR before. `origin` is the mart's own event key: the invoice line or state
-- declaration the replay emitted the movement from, `inferred:<subscription>:<last paid period
-- end>` for the terminal state of revenue-stopped churn, `override:<id>` for an MRR override. It
-- never depends on the movement's label or amounts, so a relabel keeps the identity (review M6).
SELECT
    CAST(e.source_id AS String) AS source_key,
    CAST(e.customer_id AS String) AS stripe_customer_id,
    CAST(e.subscription_id AS String) AS subscription_id,
    CAST(multiIf(
        e.origin != '', e.origin,
        e.state_kind = 'terminal_zero_state',
            concat('inferred:', e.subscription_id, ':', toString(toUnixTimestamp(e.event_ts))),
        e.invoice_id != '' OR ifNull(e.line_id, '') != '',
            concat('line:', e.invoice_id, ':', ifNull(e.line_id, ''), ':', ifNull(e.subscription_item_id, ''), ':', e.state_kind),
        concat('ts:', toString(toUnixTimestamp(e.event_ts)), ':', e.state_kind)) AS String) AS origin,
    CAST(toUnixTimestamp(e.event_ts) AS Int64) AS effective_epoch,
    CAST(e.reason AS String) AS kind,
    CAST(e.mrr_delta AS Int64) AS mrr_delta_cents,
    CAST(e.customer_mrr_after - e.mrr_delta AS Int64) AS mrr_before_cents,
    CAST(e.customer_mrr_after AS Int64) AS mrr_after_cents,
    CAST(multiIf(
        p.line_interval = 'year' OR (p.line_interval = 'month' AND p.line_interval_count = 12), 'year',
        p.line_interval = 'month' AND p.line_interval_count = 3, 'quarter',
        p.line_interval = '' AND p.item_interval = 'year', 'year',
        'month') AS String) AS billing_interval,
    CAST(if(p.plan_key != '', p.plan_key, p.line_price_id) AS String) AS plan_key,
    CAST(if(s.currency != '', s.currency, p.line_currency) AS String) AS currency,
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
ORDER BY e.source_id, e.customer_id, e.subscription_id, e.event_ts, e.event_order, e.invoice_id, e.line_order, e.line_id
