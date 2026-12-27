-- classification: every restricted class a thread's grants have carried (plan threads-ux-v2 D5,
-- THR-FR-61/62) and the untitled flag of D7. Expand only: two new columns with defaults; the old
-- `inherited_class` and `open_web` columns and `thread_source` stay until the contract step.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The thread's classes; never lowered. `data_class` keeps the primary one for the platform's
-- single-class projections (graph entity, change feed, ADR-0009).
ALTER TABLE threads.thread ADD COLUMN classes text[] NOT NULL DEFAULT '{}';
-- True while the thread still has the placeholder title "New thread" (D7).
ALTER TABLE threads.thread ADD COLUMN untitled boolean NOT NULL DEFAULT false;

-- Backfill from the single class the thread inherited.
UPDATE threads.thread SET classes = ARRAY[inherited_class] WHERE inherited_class IS NOT NULL;
