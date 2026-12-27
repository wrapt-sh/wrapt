-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The due-date order of tasks (performance plan PF-26). No updated_at index: see the plan.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY task_due_idx ON tasks.task (due_date, id) WHERE deleted_at IS NULL AND due_date IS NOT NULL;
