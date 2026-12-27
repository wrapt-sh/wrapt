-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- At most one thread per loop run (AG6d plan D2 step 1): a concurrent second start of the same run
-- hits this index and re-reads the first thread.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY thread_loop_run_ref_key ON threads.thread (loop_run_ref) WHERE loop_run_ref IS NOT NULL;
