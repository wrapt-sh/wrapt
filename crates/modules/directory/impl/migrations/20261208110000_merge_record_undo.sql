-- merge_record_undo: the undo of a merge (ADR-0126 section 8, plan DR5c part 2). Expand only:
-- three nullable columns and a partial index, which nothing older reads or writes (ADR-0003,
-- N-1); the previous binary's statements on `directory.merge_record` run unchanged.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- `undone_by` is a new nullable column: every existing row holds NULL, so the foreign key check
-- scans a tiny table (one row per merge, kept 90 days) and the lock is short.
ALTER TABLE directory.merge_record
    ADD COLUMN undone_at timestamptz,
    -- squawk-ignore adding-foreign-key-constraint
    ADD COLUMN undone_by uuid REFERENCES identity."user" (id),
    ADD COLUMN undo_result jsonb;

-- Merge records are few (one per merge, kept 90 days); the table is tiny, so the lock is short.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX merge_record_undone ON directory.merge_record (undone_at, id)
    WHERE undone_at IS NOT NULL;
