-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- custom_field_def_project_key: a task custom field key is unique per project and entity type (ADR-0112, PJ8c expand). Beside the global unique, which stays until PJ8c-drop (N-1 and the writers' ON CONFLICT arbiters).
-- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY custom_field_def_project_key ON tasks.custom_field_def (project_id, entity_type, key);
