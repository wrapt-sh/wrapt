-- erasure: the ledger of analytics erasure requests (plan DT3 D23, ADR-0061 "Erasure", ADR-0019).
-- `AnalyticsPrivacy::erase` removes the Postgres identity rows in one transaction and records the
-- request here with the UUIDv5 person ids it covers (pseudonymous: they are hashes of ids that no
-- longer exist anywhere else). ClickHouse deletes are not immediate: the weekly job
-- `analytics.erasure_delete` removes the person's events, sessions and exposures and writes
-- `is_deleted` rows for the identity tables, then sets `clickhouse_done_at`; the monthly job
-- `analytics.erasure_purge` physically removes the masked rows and sets `purge_done_at`.
-- A re-run of `erase` reads the person ids from here, because the links that led to them are gone.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.erasure_request (
    request_id uuid PRIMARY KEY,
    person_ids uuid[] NOT NULL,
    created_at timestamptz NOT NULL,
    clickhouse_done_at timestamptz,
    purge_done_at timestamptz
);

CREATE INDEX erasure_request_open_idx ON analytics.erasure_request (created_at)
    WHERE clickhouse_done_at IS NULL OR purge_done_at IS NULL;
