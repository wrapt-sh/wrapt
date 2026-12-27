-- Persons (non-PII attributes; PII lives in Postgres, ADR-0062), overrides, accounts, members,
-- identity links and the unit-to-account view (ADR-0061, ADR-0075).
CREATE TABLE IF NOT EXISTS ${analytics}.persons
(   namespace LowCardinality(String), person_id UUID, user_id String, properties JSON(max_dynamic_paths = 256),
    email_domain LowCardinality(String), email_sha256 FixedString(64),   -- generic ad-platform form (ADR-0064)
    email_hmac FixedString(64),              -- CRM join key: HMAC-SHA256 of the normalised email with the shared pepper (ADR-0082)
    first_seen DateTime64(3,'UTC'),
    first_touch_channel LowCardinality(String), first_touch_source String, first_touch_campaign String,
    version UInt64, is_deleted UInt8
) ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY (namespace, person_id);

-- updated_at drives the dictionary's incremental reload (DT2 plan D5: UPDATE_FIELD 'version' on a
-- UInt64 breaks every refresh); `version` stays the link sequence (ADR-0062).
CREATE TABLE IF NOT EXISTS ${analytics}.person_overrides
(old_person_id UUID, person_id UUID, version UInt64, is_deleted UInt8, updated_at DateTime64(3, 'UTC') DEFAULT now64(3))
ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY old_person_id;

GRANT SELECT ON ${analytics}.person_overrides TO harness_dict;

-- Incremental refresh (R4-F-17): for every key touched since the last refresh the source returns the
-- state of its highest version over all its rows, and a deleted key maps to itself, so tombstones
-- and replays reach the dictionary (DT2 review M1).
CREATE DICTIONARY IF NOT EXISTS ${analytics}.person_overrides_dict (old_person_id UUID, person_id UUID, version UInt64)
PRIMARY KEY old_person_id
SOURCE(CLICKHOUSE(
    QUERY 'SELECT old_person_id, if(d = 1, old_person_id, p) AS person_id, v AS version FROM (SELECT old_person_id, argMax(person_id, version) AS p, argMax(is_deleted, version) AS d, max(version) AS v FROM ${analytics}.person_overrides WHERE old_person_id IN (SELECT old_person_id FROM ${analytics}.person_overrides WHERE {condition}) GROUP BY old_person_id)'
    UPDATE_FIELD 'updated_at' UPDATE_LAG 60
    USER 'harness_dict'))
LAYOUT(COMPLEX_KEY_HASHED()) LIFETIME(MIN 30 MAX 60);

CREATE TABLE IF NOT EXISTS ${analytics}.accounts (namespace LowCardinality(String), account_id String, name String,
    properties JSON(max_dynamic_paths = 256), created_at DateTime64(3,'UTC'), version UInt64, is_deleted UInt8)
ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY (namespace, account_id);

CREATE TABLE IF NOT EXISTS ${analytics}.account_members (namespace LowCardinality(String), account_id String, person_id UUID,
    first_seen DateTime64(3,'UTC'), last_seen DateTime64(3,'UTC'), version UInt64, is_deleted UInt8)
ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY (namespace, account_id, person_id);

-- Anonymous ID -> person links, pushed by the identity job after each Postgres commit (ADR-0062)
CREATE TABLE IF NOT EXISTS ${analytics}.identity_links (namespace LowCardinality(String), anonymous_id String, anon_person_id UUID,
    person_id UUID, first_seen DateTime64(3,'UTC'), version UInt64, is_deleted UInt8)
ENGINE = ReplacingMergeTree(version, is_deleted) ORDER BY (namespace, anonymous_id);

-- Unit -> account view for revenue per arm (ADR-0075): user rows via persons, visitor rows via identity links
CREATE VIEW IF NOT EXISTS ${analytics}.unit_account_v AS
SELECT m.namespace AS namespace, 'user' AS unit_type, p.user_id AS unit_id, m.account_id AS account_id, m.first_seen AS first_seen
FROM ${analytics}.account_members AS m FINAL
INNER JOIN ${analytics}.persons AS p FINAL ON p.namespace = m.namespace AND p.person_id = m.person_id
WHERE m.is_deleted = 0 AND p.is_deleted = 0
UNION ALL
SELECT m.namespace, 'visitor', l.anonymous_id, m.account_id, greatest(m.first_seen, l.first_seen)
FROM ${analytics}.account_members AS m FINAL
INNER JOIN ${analytics}.identity_links AS l FINAL ON l.namespace = m.namespace AND l.person_id = m.person_id
WHERE m.is_deleted = 0 AND l.is_deleted = 0;
