-- One page of customers, largest MRR first (keyset on (mrr desc, source, customer)). Parameters:
-- source, q ('' = none), plan, interval, status ('active' | 'paying' | 'past_due' | 'churned' |
-- 'all'), mrr_min, mrr_max (-1 = none for max), seats_min, seats_max (-1 = none), cohort ('' or a
-- day), mapped (-1 any, 1 mapped, 0 unmapped), linked (keys 'source/customer' of linked customers;
-- only read when mapped >= 0), after_mrr / after_source / after_customer (the cursor; has_after),
-- limit. `total` counts all matches. Placeholders: ${build}, ${plan}.
WITH customers AS
(
    SELECT
        c.source_id AS source_id,
        c.customer_id AS customer_id,
        c.customer_name AS customer_name,
        c.email AS email,
        c.current_mrr AS mrr,
        c.total_quantity AS seats,
        c.currency AS currency,
        multiIf(c.current_mrr = 0, 'churned', pd.past_due = 1, 'past_due', 'paying') AS status,
        ifNull(pl.plan, '') AS plan,
        ifNull(pl.billing_interval, '') AS billing_interval,
        fp.first_paid AS first_paid
    FROM ${build}.customer_snapshot AS c
    INNER JOIN
    (
        SELECT source_id, customer_id, min(event_ts) AS first_paid
        FROM ${build}.subscription_mrr_events
        WHERE reason IN ('new', 'reactivation', 'expansion', 'contraction', 'churn')
        GROUP BY source_id, customer_id
    ) AS fp
        ON fp.source_id = c.source_id AND fp.customer_id = c.customer_id
    LEFT JOIN
    (
        SELECT source_id, customer_id, 1 AS past_due
        FROM ${build}.subscription_mrr
        WHERE status = 'past_due' AND mrr > 0
        GROUP BY source_id, customer_id
    ) AS pd
        ON pd.source_id = c.source_id AND pd.customer_id = c.customer_id
    LEFT JOIN
    (
        SELECT s.source_id AS source_id, s.customer_id AS customer_id,
            argMax(p.plan, s.mrr) AS plan, argMax(p.billing_interval, s.mrr) AS billing_interval
        FROM ${build}.subscription_mrr AS s
        LEFT JOIN (${plan}) AS p ON p.source_id = s.source_id AND p.subscription_id = s.subscription_id
        GROUP BY s.source_id, s.customer_id
    ) AS pl
        ON pl.source_id = c.source_id AND pl.customer_id = c.customer_id
    WHERE {source:String} = 'all' OR c.source_id = {source:String}
),
filtered AS
(
    SELECT * FROM customers
    WHERE ({q:String} = '' OR positionCaseInsensitive(customer_name, {q:String}) > 0
            OR positionCaseInsensitive(arrayElement(splitByChar('@', email), 2), {q:String}) > 0
            OR customer_id = {q:String})
        AND ({plan:String} = '' OR plan = {plan:String})
        AND ({interval:String} = '' OR billing_interval = {interval:String})
        AND (multiIf({status:String} = 'all', 1, {status:String} = 'active', status != 'churned', status = {status:String}))
        AND mrr >= {mrr_min:Int64} AND ({mrr_max:Int64} < 0 OR mrr <= {mrr_max:Int64})
        AND seats >= {seats_min:Int64} AND ({seats_max:Int64} < 0 OR seats <= {seats_max:Int64})
        AND ({cohort:String} = '' OR toString(toStartOfMonth(first_paid)) = {cohort:String})
        AND ({mapped:Int8} < 0 OR (has({linked:Array(String)}, concat(source_id, '/', customer_id)) = ({mapped:Int8} = 1)))
),
counted AS
(
    SELECT *, count() OVER () AS total FROM filtered
)
SELECT
    CAST(source_id AS String) AS source_key,
    CAST(customer_id AS String) AS customer_id,
    CAST(customer_name AS String) AS customer_name,
    CAST(email AS String) AS email,
    CAST(mrr AS Int64) AS mrr,
    CAST(seats AS Int64) AS seats,
    CAST(currency AS String) AS currency,
    CAST(status AS String) AS status,
    CAST(plan AS String) AS plan,
    CAST(billing_interval AS String) AS billing_interval,
    CAST(toDate(first_paid) AS String) AS paying_since,
    CAST(toStartOfMonth(first_paid) AS String) AS cohort,
    CAST(total AS Int64) AS total
FROM counted
WHERE {has_after:UInt8} = 0 OR mrr < {after_mrr:Int64}
    OR (mrr = {after_mrr:Int64} AND (source_id, customer_id) > ({after_source:String}, {after_customer:String}))
ORDER BY mrr DESC, source_id, customer_id
LIMIT {limit:UInt32}
