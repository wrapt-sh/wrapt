-- The `revenue_api` database (DT7c D3, D13, ADR-0073 decision 4, ADR-0075 section 4): the
-- publication pointer and the read views other modules query. The views are typed placeholders
-- (`WHERE 0`) until the first build is published; publishing re-creates them over the build database.
CREATE DATABASE IF NOT EXISTS ${revenue_api};

-- Append-only: the current build is `argMax(build, generation)`.
CREATE TABLE IF NOT EXISTS ${revenue_api}.publication
(
    generation UInt64,
    build UInt64,
    build_db String,
    data_through DateTime64(3, 'UTC'),
    published_at DateTime64(3, 'UTC')
)
ENGINE = MergeTree
ORDER BY generation;

CREATE VIEW IF NOT EXISTS ${revenue_api}.account_revenue_facts AS
SELECT
    CAST('' AS String) AS source_id,
    CAST('' AS String) AS stripe_customer_id,
    CAST('' AS String) AS account_ref,
    CAST('' AS String) AS company_ref,
    CAST(toDateTime(0, 'UTC') AS DateTime('UTC')) AS event_ts,
    CAST('new' AS Enum8('new' = 1, 'expansion' = 2, 'contraction' = 3, 'churn' = 4, 'reactivation' = 5)) AS kind,
    CAST(0 AS Int64) AS mrr_delta_cents,
    CAST(0 AS Int64) AS mrr_after_cents,
    CAST('' AS LowCardinality(String)) AS billing_interval,
    CAST('' AS LowCardinality(String)) AS plan_key,
    CAST('' AS LowCardinality(String)) AS currency,
    CAST(0 AS UInt8) AS inferred
WHERE 0;

CREATE VIEW IF NOT EXISTS ${revenue_api}.account_revenue_summary AS
SELECT
    CAST('' AS String) AS account_ref,
    CAST('' AS String) AS company_ref,
    CAST('' AS String) AS source_id,
    CAST(toDateTime(0, 'UTC') AS DateTime('UTC')) AS first_paid_at,
    CAST(0 AS Int64) AS initial_mrr_cents,
    CAST('' AS LowCardinality(String)) AS initial_interval,
    CAST(0 AS Int64) AS current_mrr_cents,
    CAST('paying' AS Enum8('paying' = 1, 'past_due' = 2, 'churned' = 3)) AS status,
    CAST(toDateTime(0, 'UTC') AS DateTime('UTC')) AS last_movement_at
WHERE 0;
