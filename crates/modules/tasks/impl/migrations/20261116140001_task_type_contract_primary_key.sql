-- task_type_contract_primary_key: contract step of ADR-0112 (PJ8c types fk, release 3 of 3). The per-project unique index task_type_project_key (project_id, key) becomes the primary key, so a task type is identified by its project and key. USING INDEX reuses the index (no scan, no second index) and keeps its name, so everything that names it is unchanged. Both columns are NOT NULL (key since the table was created, project_id since PJ8a).
-- Release 2 never names the key: its inserts use ON CONFLICT (project_id, key), which a primary key satisfies.
-- squawk-ignore-file prefer-robust-stmts
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

ALTER TABLE tasks.task_type ADD CONSTRAINT task_type_project_key PRIMARY KEY USING INDEX task_type_project_key;
