-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- space_private_project: one private space per owner and project (ADR-0112, PJ3). The old space_private_owner index stays until PJ8 because N-1 uses it as its ON CONFLICT arbiter.
-- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY space_private_project ON notes.space (owner_id, project_id) WHERE kind = 'private';
