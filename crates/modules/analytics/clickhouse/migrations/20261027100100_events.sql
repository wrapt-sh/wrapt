-- analytics.events: the raw event table (ADR-0061), ReplacingMergeTree on the client UUIDv7,
-- weekly partitions, 25 months of retention.
CREATE TABLE IF NOT EXISTS ${analytics}.events
(
    uuid UUID,                                   -- client UUIDv7; dedupe key
    property_id UInt16, namespace LowCardinality(String),   -- B14; identity namespace (one per product)
    event LowCardinality(String),
    timestamp DateTime64(3,'UTC'), received_at DateTime64(3,'UTC'),
    _inserted_at DateTime64(3,'UTC') DEFAULT now64(3),      -- watermark for jobs
    batch_id UUID,
    source Enum8('web'=1,'app'=2,'server'=3,'cli'=4,'import'=5), environment LowCardinality(String),
    -- identity (ADR-0062)
    anonymous_id String, user_id String, person_id UUID, account_id String, session_id String,
    visitor_hash UInt64, id_mode Enum8('cookie'=1,'cookieless'=2,'server'=3,'import'=4),
    -- consent at collection (ADR-0068)
    consent_analytics Enum8('unknown'=0,'granted'=1,'denied'=2,'not_required'=3,'exempt'=4),
    consent_ad_storage Enum8('unknown'=0,'granted'=1,'denied'=2),
    consent_ad_user_data Enum8('unknown'=0,'granted'=1,'denied'=2),
    consent_ad_personalization Enum8('unknown'=0,'granted'=1,'denied'=2),
    -- web context
    host LowCardinality(String), path String, url_query String,          -- query minus click IDs and PII params
    referrer String, referrer_domain LowCardinality(String), referrer_class LowCardinality(String),
    utm_source LowCardinality(String), utm_medium LowCardinality(String), utm_campaign String, utm_term String, utm_content String,
    click_id_type LowCardinality(String), click_id String,
    -- device and geo (IP not stored)
    country LowCardinality(FixedString(2)), region LowCardinality(String), city String, asn UInt32,
    browser LowCardinality(String), browser_version LowCardinality(String), os LowCardinality(String),
    device_type LowCardinality(String), screen_width UInt16, locale LowCardinality(String),
    -- app context and quality
    app_version LowCardinality(String), lib LowCardinality(String), lib_version LowCardinality(String),
    is_bot UInt8, bot_reason LowCardinality(String), is_internal UInt8,
    schema_status Enum8('planned'=1,'unplanned'=2,'violation'=3),
    properties JSON(max_dynamic_paths = 1024, max_dynamic_types = 16, value Nullable(Float64), currency LowCardinality(String)),

    INDEX idx_user user_id TYPE bloom_filter(0.01) GRANULARITY 4,
    INDEX idx_anon anonymous_id TYPE bloom_filter(0.01) GRANULARITY 4,
    INDEX idx_account account_id TYPE bloom_filter(0.01) GRANULARITY 4,
    INDEX idx_path path TYPE tokenbf_v1(8192, 3, 0) GRANULARITY 4   -- size re-set from measured distinct tokens in the load test
)
ENGINE = ReplacingMergeTree(_inserted_at)
PARTITION BY toMonday(timestamp)                                      -- weekly: ~110 partitions over 25 months
ORDER BY (property_id, toDate(timestamp), event, cityHash64(person_id), uuid)
TTL toDateTime(timestamp) + INTERVAL 25 MONTH DELETE
SETTINGS index_granularity = 8192, ttl_only_drop_parts = 1;
