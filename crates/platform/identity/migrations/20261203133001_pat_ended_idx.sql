-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job reads ended credentials by when they ended: the earlier of expiry and
-- revocation. The expiry-only index stays for the other readers.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY pat_ended_idx
  ON identity.pat ((least(expires_at, coalesce(revoked_at, expires_at))));
