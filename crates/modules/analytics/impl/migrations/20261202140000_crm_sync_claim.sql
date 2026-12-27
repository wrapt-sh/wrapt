-- crm_sync_claim: the durable claim of one CRM sync writer (plan db-external-calls-analytics D1,
-- ADR-0061 "As built (external calls)" pattern, ADR-0062 CC6 D20). A CRM sync run or the CRM
-- plugin purge's cleanup commits this row in a short transaction (a holder, a lease), writes to
-- ClickHouse with no transaction open, renews the lease while it works, and deletes the row in a
-- second short transaction. At most one row: one CRM sync writer at a time. `cursor_seen` is the
-- `job_cursor` row's `updated_at` when the holder started; the release repair uses it to see a
-- cleanup that reset the cursor meanwhile. An erasure and the Analytics plugin purge do not pass a
-- live row; an expired row is taken over by one recoverer, settled (no query of the old holder
-- still runs in ClickHouse), repaired and deleted. The row holds no personal data.
-- Expand only: an older release neither reads nor writes the table (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.crm_sync_claim (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    holder uuid NOT NULL,
    cursor_seen timestamptz NULL,
    claimed_at timestamptz NOT NULL,
    lease_until timestamptz NOT NULL
);
