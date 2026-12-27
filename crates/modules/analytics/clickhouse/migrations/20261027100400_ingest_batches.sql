-- Batch ledger support for the reconciler (ADR-0060, ADR-0061): rows per received hour and batch.
CREATE TABLE IF NOT EXISTS ${analytics}.ingest_batches (received_hour DateTime, batch_id UUID, rows UInt64)
ENGINE = SummingMergeTree ORDER BY (received_hour, batch_id) TTL received_hour + INTERVAL 7 DAY;

CREATE MATERIALIZED VIEW IF NOT EXISTS ${analytics}.ingest_batches_mv TO ${analytics}.ingest_batches AS
SELECT toStartOfHour(received_at) AS received_hour, batch_id, count() AS rows FROM ${analytics}.events GROUP BY received_hour, batch_id;
