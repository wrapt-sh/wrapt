-- task_type_contract_drop_task_type_pkey: contract step of ADR-0112 (PJ8c types seed, release 2 of 3). The per-project unique index task_type_project_key (project_id, key) is the key now, so two projects can each have a dev type. The foreign keys on it are dropped by the two files before this one. The key columns stay NOT NULL. Release 1 never names the primary key (no ON CONFLICT on it, no insert into the table).
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE tasks.task_type DROP CONSTRAINT IF EXISTS task_type_pkey;
