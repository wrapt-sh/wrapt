-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (notes.retention_logs) reads the page-creation ledger oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY create_request_created_idx ON notes.create_request (created_at);
