-- analytics.ingest_counters: the edge's process-local counters (DT6b I4, review M6, PA-FR-55).
-- Every minute each edge pod writes what changed since its previous flush, one row per property,
-- counter and reason, beside the event batches. `counter` is one of `received`, `accepted`,
-- `rejected`, `dropped`, `pii_removed`, `registry_pii`, `schema_planned`, `schema_unplanned`,
-- `schema_violation`, `bot`, `rate_limited`; `reason` is the refusal, drop, personal-data kind or
-- violated rule, empty where a counter has none. Counts only: no event content, no ids of
-- people. Rows of one key add up when parts merge, so readers still `sum(value)`.
CREATE TABLE IF NOT EXISTS ${analytics}.ingest_counters
(
    minute DateTime('UTC'),
    pod LowCardinality(String),
    property_id UInt16,
    counter LowCardinality(String),
    reason LowCardinality(String),
    value UInt64
)
ENGINE = SummingMergeTree(value)
PARTITION BY toYYYYMM(minute)
ORDER BY (property_id, minute, counter, reason, pod)
TTL minute + INTERVAL 90 DAY DELETE;
