-- thread_drop_project_trigger: contract step of ADR-0112 (PJ8e). The expand-step trigger gave a
-- thread the first project when the PJ2-era binary inserted it without platform_project_id. The
-- previous release (PJ8d) always writes the column, so the trigger and its function go.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

DROP TRIGGER IF EXISTS thread_platform_project_default ON threads.thread;
-- squawk-ignore ban-drop-function
DROP FUNCTION IF EXISTS threads.thread_platform_project_default();
