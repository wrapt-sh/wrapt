-- Side channels and evidence (ADR-0061; forward_context from ADR-0064).
CREATE TABLE IF NOT EXISTS ${analytics}.identify_pii_queue (namespace LowCardinality(String), person_id UUID, user_id String,
    anonymous_id String, traits String, received_at DateTime64(3,'UTC'), _inserted_at DateTime64(3,'UTC') DEFAULT now64(3))
ENGINE = MergeTree ORDER BY _inserted_at TTL toDateTime(_inserted_at) + INTERVAL 7 DAY;

CREATE TABLE IF NOT EXISTS ${analytics}.consent_records (property_id UInt16, anonymous_id String, visitor_hash UInt64,
    region LowCardinality(String), mode LowCardinality(String), policy_version UInt32,
    signals_before String, signals_after String, source LowCardinality(String), banner_version LowCardinality(String),
    timestamp DateTime64(3,'UTC'))
ENGINE = MergeTree PARTITION BY toYYYYMM(timestamp) ORDER BY (property_id, anonymous_id, timestamp)
TTL toDateTime(timestamp) + INTERVAL 3 YEAR DELETE;   -- ADR-0019: life of processing + 3 years; the sweeper extends rows whose consent is still in force (legal-obligation retention, ADR-0068)

CREATE TABLE IF NOT EXISTS ${analytics}.forward_context
( uuid UUID, property_id UInt16, user_agent String, _inserted_at DateTime64(3,'UTC') DEFAULT now64(3) )
ENGINE = MergeTree ORDER BY uuid TTL toDateTime(_inserted_at) + INTERVAL 8 DAY;
