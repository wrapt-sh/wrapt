-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- label_project_name: a label name is unique per project (ADR-0112, PJ3). Beside the global label_name, which N-1 uses as its ON CONFLICT arbiter and which stays until PJ8.
-- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY label_project_name ON tasks.label (project_id, lower(name));
