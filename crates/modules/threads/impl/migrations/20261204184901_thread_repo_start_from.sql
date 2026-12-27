-- thread_repo_start_from: threads-composer TC3 (`CreateThread.base_branch`, ADR-0117 amendment
-- "Start branch"). Expand only (ADR-0003).
--
-- One nullable column on threads.thread_repo, metadata-only on PostgreSQL 17:
-- * start_from: the branch (validated by the create path, as `branch` is), the branch a thread's new branch starts from where the repository has it
--   upstream; NULL means the repository's base_branch, as before. The binding carries it as
--   `RepoSpec.start_from`.
--
-- No backfill: every existing thread started from its base branches.
--
-- The statement is idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) does not read the column, so rolling back needs no data
-- change. To remove it after a rollback: ALTER TABLE threads.thread_repo DROP COLUMN start_from.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.thread_repo
    ADD COLUMN IF NOT EXISTS start_from text;
