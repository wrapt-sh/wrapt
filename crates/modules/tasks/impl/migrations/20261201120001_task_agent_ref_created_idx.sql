-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY task_agent_ref_created_idx ON tasks.task ((created_via->'agent'->>'ref'), created_at);
