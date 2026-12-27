-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- type_field_project_key: a type field is unique per project, type key and field key (ADR-0112, PJ8c drop). Beside the primary key, which stays until release 2.
-- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY type_field_project_key ON tasks.type_field (project_id, type_key, field_key);
