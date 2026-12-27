-- merge_move: what each merge moved in Tasks (ADR-0126 section 8, DR5b). One row per task field a
-- merge re-pointed: a ref-typed custom field (`custom.company`, `custom.contact`, ...) that named
-- a merged-away person or organization, or the `source_ref` of a task created from a deal that
-- became `merged`. It holds the merge record's id (the Directory's for a person or organization,
-- the CRM's for a deal), the task, the field, the value before and after (keys only: `P-n`, `C-n`,
-- `D-n`) and the task's version after the move, so an undo reverses only what the merge changed
-- and only while the task was not edited since. `(merge_record_id, task_id, field)` is the key,
-- so a replayed event or a reconciler pass logs nothing twice. Kept 90 days (the retention rule
-- `tasks.merge_move`); a legal hold on the task keeps the row. `directory_merged_state` is the
-- reconciler's watermark.
-- Expand-only: the previous binary never reads or writes either table.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS tasks.merge_move (
    merge_record_id uuid NOT NULL,
    task_id uuid NOT NULL,
    field text NOT NULL,
    task_key text NOT NULL,
    before_value text NOT NULL,
    after_value text NOT NULL,
    task_version bigint,
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (merge_record_id, task_id, field)
);
CREATE INDEX IF NOT EXISTS merge_move_at ON tasks.merge_move (at);
CREATE INDEX IF NOT EXISTS merge_move_task ON tasks.merge_move (task_id);

CREATE TABLE IF NOT EXISTS tasks.directory_merged_state (
    name text PRIMARY KEY,
    after_at timestamptz,
    after_id uuid,
    updated_at timestamptz NOT NULL DEFAULT now()
);
