-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (revenue.retention_logs) reads Stripe events oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY stripe_event_received_idx ON revenue.stripe_event (received_at);
