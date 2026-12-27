-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (crm.retention_logs) reads guard rows oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY web_day_asof_as_of_idx ON crm.web_day_asof (as_of);
