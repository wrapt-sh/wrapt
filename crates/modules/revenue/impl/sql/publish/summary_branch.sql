-- One build database's branch of account_revenue_summary (plan DT7c D13). Placeholders: ${build},
-- ${build_number}, ${revenue_dict}, ${revenue_api}. One row per mapped account with any paid
-- history, from the published facts (so the account and company come from the dictionary) and the
-- build's customer_snapshot (current MRR) and subscription_mrr (past due).
SELECT
    c.account_ref AS account_ref,
    anyIf(c.company_ref, c.company_ref != '') AS company_ref,
    CAST(argMin(c.source_id, c.first_ts) AS String) AS source_id,
    CAST(min(c.first_ts) AS DateTime('UTC')) AS first_paid_at,
    CAST(argMin(c.first_mrr, c.first_ts) AS Int64) AS initial_mrr_cents,
    CAST(argMin(c.first_interval, c.first_ts) AS LowCardinality(String)) AS initial_interval,
    CAST(sum(c.current_mrr) AS Int64) AS current_mrr_cents,
    CAST(multiIf(sum(c.current_mrr) = 0, 'churned', max(c.past_due) = 1, 'past_due', 'paying')
        AS Enum8('paying' = 1, 'past_due' = 2, 'churned' = 3)) AS status,
    CAST(max(c.last_ts) AS DateTime('UTC')) AS last_movement_at
FROM
(
    SELECT
        f.source_id AS source_id,
        f.stripe_customer_id AS customer_id,
        f.account_ref AS account_ref,
        f.company_ref AS company_ref,
        min(f.event_ts) AS first_ts,
        argMin(f.mrr_after_cents, (f.event_ts, f.kind)) AS first_mrr,
        argMin(f.billing_interval, (f.event_ts, f.kind)) AS first_interval,
        max(f.event_ts) AS last_ts,
        any(cs.current_mrr) AS current_mrr,
        max(ifNull(pd.past_due, 0)) AS past_due
    FROM ${revenue_api}.account_revenue_facts AS f
    LEFT JOIN ${build}.customer_snapshot AS cs
        ON cs.source_id = f.source_id AND cs.customer_id = f.stripe_customer_id
    LEFT JOIN
    (
        SELECT source_id, customer_id, 1 AS past_due
        FROM ${build}.subscription_mrr
        WHERE status = 'past_due' AND mrr > 0
        GROUP BY source_id, customer_id
    ) AS pd
        ON pd.source_id = f.source_id AND pd.customer_id = f.stripe_customer_id
    WHERE f.account_ref != ''
        AND ${build_number} = (SELECT argMax(build, generation) FROM ${revenue_api}.publication)
    GROUP BY f.source_id, f.stripe_customer_id, f.account_ref, f.company_ref
) AS c
GROUP BY c.account_ref
