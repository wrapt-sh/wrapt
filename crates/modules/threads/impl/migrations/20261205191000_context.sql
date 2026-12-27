-- context: TC10 the context ring (program threads-composer). Expand only (ADR-0003).
--
-- threads.thread keeps the latest `context.report` of the thread's agent: the tokens of its last
-- main-loop request (context_tokens) and the model's context window (context_window; the report's
-- own, else the core's model table). context_at is the report's own time and context_generation
-- the sandbox generation of the batch that carried it: together they order reports, so an
-- out-of-order retry never replaces a newer one, while a newer generation always does (its
-- machine's clock may be behind). Only the thread detail reads them, and only when the machine
-- announced context_v1.
--
-- Nullable columns without a default are metadata-only on PostgreSQL 17. No backfill: a thread
-- has no figure until its agent reports one.
--
-- The statement is idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) does not read the columns, so rolling back needs no data
-- change. To remove them after a rollback: ALTER TABLE threads.thread DROP COLUMN
-- context_tokens, DROP COLUMN context_window, DROP COLUMN context_at, DROP COLUMN
-- context_generation.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.thread
    ADD COLUMN IF NOT EXISTS context_tokens bigint,
    ADD COLUMN IF NOT EXISTS context_window bigint,
    ADD COLUMN IF NOT EXISTS context_at timestamptz,
    ADD COLUMN IF NOT EXISTS context_generation bigint;
