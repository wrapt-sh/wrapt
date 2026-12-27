-- merge_move_undo: the undo of a merge Meetings applied (ADR-0126 section 8, plan DR5c part 2).
-- Expand only: two nullable columns, which nothing older reads or writes (ADR-0003, N-1); the
-- previous binary's statements on `meetings.merge_move` run unchanged. `undone_at` says the row
-- was looked at by an undo (the undo is idempotent by it), `undo_outcome` says what became of it:
-- `restored`, or kept as it was because it `kept_changed` after the merge, was `kept_deleted`
-- after it, or `kept_conflict` (restoring it would collide with a row that exists now). Outcomes
-- only, never a value. The undo's reconciler keeps its watermark in
-- `meetings.directory_merged_state` under its own row name (`unmerge`).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The log is small (rows of the last 90 days); the lock is short.
ALTER TABLE meetings.merge_move
    ADD COLUMN IF NOT EXISTS undone_at timestamptz,
    ADD COLUMN IF NOT EXISTS undo_outcome text;
