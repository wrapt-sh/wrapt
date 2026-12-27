-- PJ8h T4 (ADR-0112 "PJ8h notes", ADR-0003 expand step): a deal's price snapshot keeps the row id of
-- its Revenue source beside the old `source_key`. The key is unique per project, not across them, so
-- the id is what a refresh matches on.
--
-- Expand only, N-1 safe: the column is nullable with no default; the previous binary writes and
-- reads explicit column lists without it, so it runs unchanged (its snapshots carry the key only,
-- and the backfill job `crm.deal_price_source_backfill` fills the id from the key through the deal's
-- project). A metadata-only change on a small table, bounded by the timeouts below.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE crm.deal_price ADD COLUMN source_id uuid NULL;

COMMENT ON COLUMN crm.deal_price.source_id IS
    'Row id of the Revenue source the price was read from; null on a snapshot written before PJ8h until the backfill fills it.';
