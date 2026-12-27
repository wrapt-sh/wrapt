-- session_writer: the lease of one session writer per property (plan db-external-calls-rest D2,
-- ADR-0061 "One writer per property"). A writer (the 5-minute run, the nightly run, Web's session
-- rebuild) commits a row in a short fenced transaction, rewrites the property's sessions in
-- ClickHouse with no transaction open and no pooled connection held, renews the lease while it
-- works and deletes the row when it is done. An expired row is recovered by the next writer once
-- no query of the old holder (query id prefix `analytics-sessions-<holder>-`) runs in ClickHouse.
-- The plugin purge does not pass a live row. Holds no personal data.
-- Expand only: an older release neither reads nor writes the table (ADR-0003, N-1); it excludes
-- writers through the session-level advisory lock, which a newer writer also takes.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.session_writer (
    property_id bigint PRIMARY KEY,
    holder uuid NOT NULL,
    claimed_at timestamptz NOT NULL,
    lease_until timestamptz NOT NULL
);
