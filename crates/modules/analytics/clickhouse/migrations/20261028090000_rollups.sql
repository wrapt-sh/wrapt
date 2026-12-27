-- Rollups for long web ranges (ADR-0061, plan DT3 D21), filled by the session job from
-- deduplicated events and sessions, never by materialized views on `events`.
--
-- Each (property_id, day) is rebuilt as a whole with a new `version` (the rebuild time in ms, or
-- one more than the previous version); the rows of older versions are deleted after the rebuild.
-- `day` is the date in the property's reporting time zone. Read the `*_v` views: they return only
-- the latest version of each (property_id, day), so a half-finished rebuild is never visible.
--
-- `visitors` counts the WEB-FR-26 visitors within the row's own dimensions, so it cannot be summed
-- across rows: distinct cookie anonymous ids, plus distinct identified persons without a cookie
-- (no anonymous id, e.g. server events), plus distinct cookieless visitor hashes. A cookie that
-- identifies itself therefore stays one visitor, and two cookies of one person are two. Multi-day
-- totals count raw ids at query time (WEB-FR-26).
-- `visitors_cookieless` counts distinct cookieless visitor hashes for the "includes estimate" label.

-- Pageviews per day and page (WEB-FR-24, WEB-FR-25).
CREATE TABLE IF NOT EXISTS ${analytics}.pageviews_daily
(
    property_id UInt16, day Date, version UInt64,
    host LowCardinality(String), path String,
    country LowCardinality(FixedString(2)), device_type LowCardinality(String),
    consent_analytics Enum8('unknown'=0,'granted'=1,'denied'=2,'not_required'=3,'exempt'=4),
    is_bot UInt8, is_internal UInt8,
    pageviews UInt64, visitors UInt64, visitors_cookieless UInt64
) ENGINE = MergeTree
PARTITION BY toYYYYMM(day)
ORDER BY (property_id, day, version, host, path)
TTL day + INTERVAL 25 MONTH DELETE;

-- Sessions per local day and hour (WEB-FR-22, WEB-FR-23, WEB-FR-25); `hour` is the UTC hour of the
-- session start.
CREATE TABLE IF NOT EXISTS ${analytics}.sessions_hourly
(
    property_id UInt16, day Date, hour DateTime('UTC'), version UInt64,
    channel LowCardinality(String), referrer_domain LowCardinality(String),
    utm_source LowCardinality(String), utm_medium LowCardinality(String), utm_campaign String,
    country LowCardinality(FixedString(2)), device_type LowCardinality(String),
    consent_analytics Enum8('unknown'=0,'granted'=1,'denied'=2,'not_required'=3,'exempt'=4),
    is_bot UInt8, is_internal UInt8,
    sessions UInt64, visitors UInt64, pageviews UInt64, events UInt64,
    bounces UInt64, engaged_sessions UInt64, duration_ms UInt64, engaged_ms UInt64
) ENGINE = MergeTree
PARTITION BY toYYYYMM(day)
ORDER BY (property_id, day, version, hour, channel)
TTL day + INTERVAL 25 MONTH DELETE;

-- The latest version of each (property_id, day).
CREATE VIEW IF NOT EXISTS ${analytics}.pageviews_daily_v AS
SELECT * EXCEPT (version)
FROM ${analytics}.pageviews_daily
WHERE (property_id, day, version) IN
    (SELECT property_id, day, max(version) FROM ${analytics}.pageviews_daily GROUP BY property_id, day);

CREATE VIEW IF NOT EXISTS ${analytics}.sessions_hourly_v AS
SELECT * EXCEPT (version)
FROM ${analytics}.sessions_hourly
WHERE (property_id, day, version) IN
    (SELECT property_id, day, max(version) FROM ${analytics}.sessions_hourly GROUP BY property_id, day);
