-- reconcile_claim: the durable claim of one archive part load (plan db-external-calls-analytics D2,
-- ADR-0061 "As built (external calls)" pattern, ADR-0060). The reconciler commits one row per part
-- load in flight (a holder, a lease) in a short fenced transaction, inserts into ClickHouse with no
-- transaction open, renews the lease while it works, and deletes the row afterwards. The Analytics
-- plugin purge does not pass a live row; an expired row is taken over by one recoverer, the old
-- holder's queries are settled, and the row is deleted. `batch_id` and `part` say which part the
-- holder loads. The row holds no personal data.
-- Expand only: an older release neither reads nor writes the table (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.reconcile_claim (
    id uuid PRIMARY KEY,
    holder uuid NOT NULL,
    batch_id uuid NOT NULL,
    part text NOT NULL,
    claimed_at timestamptz NOT NULL,
    lease_until timestamptz NOT NULL
);
