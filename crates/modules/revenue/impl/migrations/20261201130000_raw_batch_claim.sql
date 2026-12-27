-- raw_batch: the durable claim of one raw write batch (plan db-revenue-ingest-claim, ADR-0074 §7).
-- The raw writer commits a claim (batch id, source, the customers whose personal fields the batch
-- writes in clear, a lease) together with the batch's archive lines, then inserts into ClickHouse
-- with no transaction open, then deletes the claim in a second short transaction. An erasure
-- waits for the claims that list its customer, the plugin purge waits for every claim, and the
-- archive flush holds the lines of a batch (`archive_outbox.batch_id`) until its claim is gone.
-- A claim whose lease has expired is reconciled: the batch's ClickHouse queries are stopped, the
-- async insert queue is flushed, the batch's rows of an erased customer are pseudonymised, and the
-- claim is deleted. A release first checks that its source was not purged meanwhile (an older
-- release's plugin purge does not know this table): if it was, the batch's leftovers are deleted
-- from ClickHouse before the claim is released.
--
-- No foreign keys, on purpose: a line keeps naming its batch after the claim is deleted ("claim
-- gone" is what makes it flushable), and an older release's plugin purge deletes `revenue.source`
-- rows without knowing this table. Expand only: an older release neither reads nor writes the
-- table, and writes outbox lines with a NULL `batch_id` (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE revenue.raw_batch (
    id uuid PRIMARY KEY,
    source_id uuid NOT NULL,
    source_key text NOT NULL,
    clear_customers text[] NOT NULL DEFAULT '{}',
    claimed_at timestamptz NOT NULL,
    lease_until timestamptz NOT NULL,
    -- The newest `_fetched_at` of the batch's rows. A release that finds its source purged (an
    -- older release's purge ran while the batch was in flight) deletes the warehouse rows of the
    -- source up to this time.
    max_fetched_at timestamptz NOT NULL
);

ALTER TABLE revenue.archive_outbox ADD COLUMN batch_id uuid;
