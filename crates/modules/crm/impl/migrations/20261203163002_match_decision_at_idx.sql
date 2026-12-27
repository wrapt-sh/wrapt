-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (crm.retention_logs) reads decisions oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY match_decision_at_idx ON crm.match_decision (at);
