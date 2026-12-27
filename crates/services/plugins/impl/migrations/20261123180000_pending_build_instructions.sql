-- pending_build_instructions: the admin build steps recorded with a native plugin's build request
-- (ADR-0115 section 5, PL3b-3). Expand only, own schema only: a nullable column. A request recorded
-- before this change has none; the service then rebuilds the steps from the stored index entry.
-- Qualify every object with the crate's schema (plugins.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE plugins.pending_build ADD COLUMN instructions jsonb;
