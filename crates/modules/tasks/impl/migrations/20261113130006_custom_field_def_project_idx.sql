-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- custom_field_def_project_idx: the custom field definitions of a project (ADR-0112, PJ3).
-- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY custom_field_def_project_idx ON tasks.custom_field_def (project_id);
