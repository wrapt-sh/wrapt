-- The current state of every customer with paid history in one build database, for
-- `revenue.customer_state` (plan DT7c D14). Placeholder: ${build}. Status follows the summary view:
-- churned at zero MRR, past_due while a subscription with MRR is past due, otherwise paying. The
-- plan, interval and first paid instant come from the customer's movements (movements.sql).
SELECT
    CAST(cs.source_id AS String) AS source_key,
    CAST(cs.customer_id AS String) AS stripe_customer_id,
    CAST(cs.current_mrr AS Int64) AS mrr_cents,
    CAST(multiIf(cs.current_mrr = 0, 'churned', pd.past_due = 1, 'past_due', 'paying') AS String) AS status,
    CAST(cs.total_quantity AS Int64) AS seats,
    CAST(cs.currency AS String) AS currency
FROM ${build}.customer_snapshot AS cs
LEFT JOIN
(
    SELECT source_id, customer_id, 1 AS past_due
    FROM ${build}.subscription_mrr
    WHERE status = 'past_due' AND mrr > 0
    GROUP BY source_id, customer_id
) AS pd
    ON pd.source_id = cs.source_id AND pd.customer_id = cs.customer_id
WHERE (cs.source_id, cs.customer_id) IN
(
    SELECT source_id, customer_id
    FROM ${build}.subscription_mrr_events
    WHERE reason IN ('new', 'expansion', 'contraction', 'churn', 'reactivation')
)
ORDER BY cs.source_id, cs.customer_id
