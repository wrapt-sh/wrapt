-- thread_repo.harness_opt_in: OS7d-1 (ADR-0121 P6/P8). Expand only. The repository's opt-in per
-- harness (the `harness.<id>` blocks of thread.yaml): harness id -> whether the repository opted
-- in. The statement is idempotent, so the file can be run again (the forward test does).
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.thread_repo
    ADD COLUMN IF NOT EXISTS harness_opt_in jsonb NOT NULL DEFAULT '{}'::jsonb;
