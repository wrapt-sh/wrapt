-- identity_push_claim: the durable claim of one identity push window (plan db-external-calls-rest
-- D1, ADR-0074 "As built (raw batch claim)" pattern). The identity push commits a claim row in a
-- short transaction (the window of identity rows above `pushed_seq`, the canonical persons it
-- writes, a lease), writes to ClickHouse with no transaction open, and deletes the claim in a
-- second short transaction that advances `pushed_seq`. At most one row: one push at a time. The
-- erasure delete job and the plugin purge do not pass a live claim; an expired claim is settled
-- (no query of the push still runs in ClickHouse), repaired and deleted. `persons` holds pseudonymous
-- person ids and lives only while a push is in flight.
-- Expand only: an older release neither reads nor writes the table (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.identity_push_claim (
    id uuid PRIMARY KEY,
    lower_seq bigint NOT NULL,
    upper_seq bigint NOT NULL,
    persons uuid[] NOT NULL,
    claimed_at timestamptz NOT NULL,
    lease_until timestamptz NOT NULL
);
