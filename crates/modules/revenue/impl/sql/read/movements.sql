-- Customer-level movements of the period (the rows of the published facts view plus the
-- subscription, the origin and the customer's name). Parameters: source, from, to, kind ('' = any),
-- customer ('' = any), use_customers (1: only the customers named in `customers`, keys
-- 'source/customer', a saved segment), customers, order ('largest' | 'newest'), limit. `total` counts all matches.
-- Placeholders: ${build}, ${plan}.
SELECT
    CAST(e.source_id AS String) AS source_key,
    CAST(e.customer_id AS String) AS customer_id,
    CAST(e.subscription_id AS String) AS subscription_id,
    CAST(formatDateTime(e.event_ts, '%Y-%m-%dT%H:%i:%SZ', 'UTC') AS String) AS at,
    CAST(e.reason AS String) AS kind,
    CAST(e.mrr_delta AS Int64) AS mrr_delta,
    CAST(e.customer_mrr_after - e.mrr_delta AS Int64) AS mrr_before,
    CAST(e.customer_mrr_after AS Int64) AS mrr_after,
    CAST(ifNull(p.billing_interval, '') AS String) AS billing_interval,
    CAST(ifNull(p.plan, '') AS String) AS plan,
    CAST(if(s.currency != '', s.currency, ifNull(p.line_currency, '')) AS String) AS currency,
    CAST(e.reason = 'churn' AND e.state_kind = 'terminal_zero_state' AND s.status NOT IN ('', 'canceled') AS UInt8) AS inferred,
    CAST(startsWith(e.origin, 'override:') AS UInt8) AS mrr_override,
    CAST(ifNull(c.customer_name, '') AS String) AS customer_name,
    CAST(ifNull(c.email, '') AS String) AS email,
    CAST(count() OVER () AS Int64) AS total
FROM ${build}.subscription_mrr_events AS e
LEFT JOIN ${build}.subscription_mrr AS s
    ON s.source_id = e.source_id AND s.subscription_id = e.subscription_id
LEFT JOIN (${plan}) AS p
    ON p.source_id = e.source_id AND p.subscription_id = e.subscription_id
LEFT JOIN ${build}.customer_snapshot AS c
    ON c.source_id = e.source_id AND c.customer_id = e.customer_id
WHERE e.reason IN ('new', 'expansion', 'contraction', 'churn', 'reactivation')
    AND (e.mrr_delta != 0 OR e.reason = 'churn')
    AND ({source:String} = 'all' OR e.source_id = {source:String})
    AND toDate(e.event_ts, {tz:String}) >= {from:Date} AND toDate(e.event_ts, {tz:String}) <= {to:Date}
    AND ({kind:String} = '' OR e.reason = {kind:String})
    AND ({customer:String} = '' OR e.customer_id = {customer:String})
    AND ({use_customers:UInt8} = 0 OR has({customers:Array(String)}, concat(e.source_id, '/', e.customer_id)))
ORDER BY
    if({order:String} = 'largest', abs(e.mrr_delta), 0) DESC,
    e.event_ts DESC, e.source_id, e.customer_id, e.subscription_id, e.event_order
LIMIT {limit:UInt32}
