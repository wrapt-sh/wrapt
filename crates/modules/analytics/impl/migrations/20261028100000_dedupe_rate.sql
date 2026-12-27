-- dedupe_rate: the daily duplicate rate of `analytics.events` per property (plan DT3 D22,
-- ADR-0061). `analytics.dedupe_rate` job computes `count() - uniqExact(uuid)` for D-1 (UTC) and
-- upserts one row per (property, day). Not personal data: counts only.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.dedupe_rate (
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL REFERENCES analytics.property (id) ON DELETE CASCADE,
    day date NOT NULL,
    total_rows bigint NOT NULL CHECK (total_rows >= 0),
    unique_rows bigint NOT NULL CHECK (unique_rows >= 0),
    duplicate_rows bigint NOT NULL CHECK (duplicate_rows >= 0),
    rate double precision NOT NULL CHECK (rate >= 0),
    computed_at timestamptz NOT NULL,
    PRIMARY KEY (property_id, day)
);
