-- thread_drop_project_id: contract step of ADR-0112 (PJ8e). The old threads.thread.project_id held a
-- Threads project id (foreign key to threads.project; dropping the column drops the key). The
-- previous release (PJ8d) neither reads nor writes it. The legacy tables stay for PJ8f and PJ8g.
-- Rolling back two releases past this is not promised: the PJ8d binary is the floor.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- squawk-ignore ban-drop-column
ALTER TABLE threads.thread DROP COLUMN IF EXISTS project_id;
