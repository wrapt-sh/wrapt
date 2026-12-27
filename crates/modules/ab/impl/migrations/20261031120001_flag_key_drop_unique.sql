-- flag_key_drop_unique: contract step of F4-4. flag_key_live (previous migration) enforces the
-- key among live flags; the column constraint also covered deleted rows and is dropped.
-- Qualify every object with the crate's schema (experiments.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE experiments.flag DROP CONSTRAINT flag_key_key;
