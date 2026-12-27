-- archive_flush and dict_push_claim: the durable claims of the archive flush and the dictionary
-- push (plan revenue-archive-dict-claim, ADR-0074, database audit P4).
-- The archive flush commits a claim (one row, a lease) and stamps the outbox lines it takes with the
-- claim id and the object key of their group (`flush_id`, `flush_key`), then puts the objects with no
-- transaction open, renewing the lease while a put is pending, and acknowledges (deletes the lines
-- and the claim) in a second short transaction. A claim whose lease has expired is taken over: its
-- lines are re-stamped and its objects written again under the same keys. A line whose `flush_id`
-- names no claim row counts as queued. The plugin purge fails while a claim's lease is live.
-- The dictionary push commits a claim per table with the manifest of the rows it sends (its push path
-- uses it), so an insert whose acknowledgement was lost is replayed and
-- recorded by the next push.
--
-- No foreign keys, on purpose: an older release's plugin purge deletes `revenue.archive_outbox` and
-- `revenue.source` rows without knowing these tables, and a line whose claim row is gone is
-- queued again. Expand only: an older release neither reads nor writes the new columns or tables
-- (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE revenue.archive_flush (
    id uuid PRIMARY KEY,
    claimed_at timestamptz NOT NULL,
    lease_until timestamptz NOT NULL
);

ALTER TABLE revenue.archive_outbox ADD COLUMN flush_id uuid;
ALTER TABLE revenue.archive_outbox ADD COLUMN flush_key text;

CREATE TABLE revenue.dict_push_claim (
    table_name text PRIMARY KEY,
    id uuid NOT NULL,
    claimed_at timestamptz NOT NULL,
    lease_until timestamptz NOT NULL,
    -- The rows this push sends: [{key, version, hash, deleted, row, prev}], prev = the ledger version seen (null: none).
    manifest jsonb NOT NULL DEFAULT '[]'
);
