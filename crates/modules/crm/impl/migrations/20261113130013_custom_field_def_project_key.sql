-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
-- Beside the old unique index, which stays until PJ8 (ADR-0112 "Migration"); nulls are distinct, so
-- rows without a project never conflict.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY custom_field_def_project_key ON crm.custom_field_def (project_id, entity_type, key);
