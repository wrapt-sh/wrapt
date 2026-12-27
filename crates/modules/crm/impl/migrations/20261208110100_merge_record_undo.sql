-- merge_record_undo: the undo of a merge the CRM applied (ADR-0126 section 8, plan DR5c part 2).
-- Expand only: two nullable columns, which nothing older reads or writes (ADR-0003, N-1); the
-- previous binary's statements on `crm.merge_record` run unchanged. `undone_at` says the CRM
-- restored its rows (the undo is idempotent by it), `undo_result` lists what it restored and
-- what it kept as it was, ids and reasons only, never a value. The undo's reconciler keeps its
-- watermark in `crm.directory_merged_state` under its own row name.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Merge records are few (one per merge, kept 90 days); the table is tiny, so the lock is short.
ALTER TABLE crm.merge_record
    ADD COLUMN undone_at timestamptz,
    ADD COLUMN undo_result jsonb;
