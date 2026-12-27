-- thread_git: TC8 live git status (program threads-composer). Expand only (ADR-0003).
--
-- threads.thread.git holds the latest `git.status` report of the thread's repositories as
-- threadd sent it: {repos: [{repo, branch, ahead, files_changed, additions, deletions,
-- files: [{path, additions, deletions, status}], more}], reported_at}. It is kept out of the
-- thread row loads (the file list is up to 200 paths per repository); only the thread detail
-- reads it, and only when the machine announced git_status_v1.
--
-- A nullable column without a default is metadata-only on PostgreSQL 17. No backfill: a thread
-- has no report until its guest sends the first one.
--
-- The statement is idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) does not read the column, so rolling back needs no data
-- change. To remove it after a rollback: ALTER TABLE threads.thread DROP COLUMN git.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.thread
    ADD COLUMN IF NOT EXISTS git jsonb;
