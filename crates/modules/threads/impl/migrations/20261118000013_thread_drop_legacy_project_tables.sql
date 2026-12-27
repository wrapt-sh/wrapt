-- thread_drop_legacy_project_tables: contract step of ADR-0112 (PJ8g). The Threads projects were
-- merged into platform projects (PJ5), and the code stopped reading the old tables in PJ8f. The
-- previous release (PJ8f) neither reads nor writes them; its privacy queries skip them when absent.
-- Children first (project_skill and project_repo reference project). No CASCADE: a dependent
-- object that is still there should fail the migration, not vanish. Their indexes and keys go with
-- them. Rolling back past this release is not promised: PJ8f is the floor.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- squawk-ignore ban-drop-table
DROP TABLE threads.project_skill;
-- squawk-ignore ban-drop-table
DROP TABLE threads.project_repo;
-- squawk-ignore ban-drop-table
DROP TABLE threads.project;
