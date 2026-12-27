-- Checkout sessions (ADR-0074 section 5; DT7c D3): the Stripe object that links a checkout to a
-- Harness account through `client_reference_id`. Same provenance columns as the other raw tables.
CREATE TABLE IF NOT EXISTS ${revenue_raw}.stripe_checkout_sessions
(
    source_id LowCardinality(String),
    id String,
    customer_id String DEFAULT '',
    client_reference_id String DEFAULT '',
    subscription_id String DEFAULT '',
    status LowCardinality(String) DEFAULT '',
    mode LowCardinality(String) DEFAULT '',
    created_ts DateTime DEFAULT toDateTime(0),
    deleted UInt8 DEFAULT 0,
    payload String,
    _fetched_at DateTime64(3),
    _fetch_reason LowCardinality(String),
    _event_id String DEFAULT '',
    _api_version LowCardinality(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(_fetched_at)
ORDER BY (source_id, id, _fetched_at);
