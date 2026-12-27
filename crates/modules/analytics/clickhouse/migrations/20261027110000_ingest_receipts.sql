-- Receipts for the side tables (DT3a plan D4, D14; review M1). Consent records and identify traits
-- carry the message `uuid` (replays deduplicate by it on read) and the `batch_id` of the ingest
-- batch, and each part gets a receipt of its own, so the reconciler can check and repair a batch's
-- consent and trait parts separately from its event part (`ingest_batches`, DT2).
ALTER TABLE ${analytics}.consent_records ADD COLUMN IF NOT EXISTS uuid UUID;
ALTER TABLE ${analytics}.consent_records ADD COLUMN IF NOT EXISTS batch_id UUID;
ALTER TABLE ${analytics}.identify_pii_queue ADD COLUMN IF NOT EXISTS uuid UUID;
ALTER TABLE ${analytics}.identify_pii_queue ADD COLUMN IF NOT EXISTS batch_id UUID;

CREATE TABLE IF NOT EXISTS ${analytics}.ingest_side_batches (batch_id UUID, kind LowCardinality(String), rows UInt64, inserted_hour DateTime)
ENGINE = SummingMergeTree ORDER BY (batch_id, kind) TTL inserted_hour + INTERVAL 7 DAY;

CREATE MATERIALIZED VIEW IF NOT EXISTS ${analytics}.consent_batches_mv TO ${analytics}.ingest_side_batches AS
SELECT batch_id, 'consent' AS kind, count() AS rows, toStartOfHour(now()) AS inserted_hour FROM ${analytics}.consent_records GROUP BY batch_id;

CREATE MATERIALIZED VIEW IF NOT EXISTS ${analytics}.pii_batches_mv TO ${analytics}.ingest_side_batches AS
SELECT batch_id, 'pii' AS kind, count() AS rows, toStartOfHour(now()) AS inserted_hour FROM ${analytics}.identify_pii_queue GROUP BY batch_id;
