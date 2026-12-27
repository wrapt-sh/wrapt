-- task_contract_drop_task_type_key_fkey: contract step of ADR-0112 (PJ8c types seed, release 2 of 3). A task points at its type by key alone; every project now has its own type rows, so the key is no longer unique and the composite key follows in release 3. The previous binary (release 1) never names it.
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE tasks.task DROP CONSTRAINT IF EXISTS task_type_key_fkey;
