-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (revenue.retention_logs) reads served fetch requests oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY fetch_request_requested_served_idx ON revenue.fetch_request (requested_at) WHERE served_gen >= requested_gen;
