-- merge_move_undo: the undo of a merge Tasks applied (ADR-0126 section 8, plan DR5c part 2).
-- Expand only: two nullable columns, which nothing older reads or writes (ADR-0003, N-1); the
-- previous binary's statements on `tasks.merge_move` run unchanged. `undone_at` says the row was
-- looked at by an undo (the undo is idempotent by it), `undo_outcome` says what became of it:
-- `restored`, or kept as it was because the field `kept_changed` after the merge, the task was
-- `kept_deleted` (gone or in the trash) after it, or `kept_conflict` (restoring it was refused).
-- Outcomes only, never a value. The undo's reconciler keeps its watermark in
-- `tasks.directory_merged_state` under its own row name (`unmerge`).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The log is small (rows of the last 90 days); the lock is short.
ALTER TABLE tasks.merge_move
    ADD COLUMN IF NOT EXISTS undone_at timestamptz,
    ADD COLUMN IF NOT EXISTS undo_outcome text;
