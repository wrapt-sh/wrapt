-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY fetch_request_unserved_failed_idx ON revenue.fetch_request (source_id) WHERE first_failed_at IS NOT NULL AND requested_gen > served_gen;
