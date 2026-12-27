-- claim_unsettled: the holders whose ClickHouse queries a claim row still has to settle (plan
-- db-external-calls-analytics, review M1). A takeover appends the old holder here in the same
-- statement that moves the row, and a recoverer clears an id only after it proved that holder's
-- query prefix settled, so a recovery that is cancelled or crashes after the takeover commit
-- cannot lose the original prefix. The column is independent of `holder` (execution ownership).
-- Holds only random holder ids, no personal data.
-- Expand only: a nullable-free column with a constant default; an older release neither reads nor
-- writes it (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE analytics.reconcile_claim ADD COLUMN unsettled uuid[] NOT NULL DEFAULT '{}';
ALTER TABLE analytics.crm_sync_claim ADD COLUMN unsettled uuid[] NOT NULL DEFAULT '{}';
ALTER TABLE analytics.expiry_obligation ADD COLUMN unsettled uuid[] NOT NULL DEFAULT '{}';
