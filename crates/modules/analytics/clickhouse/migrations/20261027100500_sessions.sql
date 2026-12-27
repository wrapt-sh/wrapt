-- analytics.sessions (ADR-0061): touched sessions rebuilt every 5 min; D-1 rebuilt nightly.
CREATE TABLE IF NOT EXISTS ${analytics}.sessions
(
    property_id UInt16, namespace LowCardinality(String),
    session_key String,      -- client session_id (UUIDv7), or for cookieless: hash(visitor_hash, first event time)
    key_date Date,           -- immutable per key (UUIDv7 time, or the first-event date encoded in the cookieless key)
    person_id UUID, anonymous_id String, user_id String, account_id String, id_mode Enum8('cookie'=1,'cookieless'=2,'server'=3,'import'=4),
    start DateTime64(3,'UTC'), end DateTime64(3,'UTC'), engaged_ms UInt32,
    pageviews UInt16, events UInt32, is_bounce UInt8, is_engaged UInt8,
    entry_path String, exit_path String, entry_host LowCardinality(String),
    referrer_domain LowCardinality(String), utm_source LowCardinality(String), utm_medium LowCardinality(String),
    utm_campaign String, click_id_type LowCardinality(String), click_id String,
    channel LowCardinality(String), channel_rules_version UInt32,
    country LowCardinality(FixedString(2)), device_type LowCardinality(String), browser LowCardinality(String), os LowCardinality(String),
    goals Array(LowCardinality(String)),
    company_id Nullable(UUID), company_source LowCardinality(String),   -- identified | account | reverse_ip (ADR-0066)
    consent_analytics Enum8('unknown'=0,'granted'=1,'denied'=2,'not_required'=3,'exempt'=4),
    is_bot UInt8, is_internal UInt8, version UInt64, is_deleted UInt8
) ENGINE = ReplacingMergeTree(version, is_deleted)
PARTITION BY toYYYYMM(key_date)
ORDER BY (property_id, session_key)           -- start is not in the key, so a late earlier event updates the same row
TTL key_date + INTERVAL 25 MONTH DELETE;
