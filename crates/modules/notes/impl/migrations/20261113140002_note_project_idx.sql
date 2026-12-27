-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- note_project_idx: the notes of a project (ADR-0112, PJ3).
-- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY note_project_idx ON notes.note (project_id);
