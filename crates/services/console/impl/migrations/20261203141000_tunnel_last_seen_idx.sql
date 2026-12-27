-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (console.retention_logs) reads tunnels by last heartbeat, oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY tunnel_last_seen_idx ON console.tunnel (last_seen_at);
