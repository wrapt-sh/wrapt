-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- job_workflow_run_index: find jobs belonging to a workflow without blocking queue writes (SV9 D9).
-- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY job_workflow_run_idx ON jobs.job (workflow_run_id) WHERE workflow_run_id IS NOT NULL;
