-- agent_grant_validate_worker_binding: validates the binding check added NOT VALID by the previous
-- migration, in its own transaction so reads are not blocked while existing rows are checked.
-- Qualify every object with the crate's schema (identity.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity.agent_grant VALIDATE CONSTRAINT agent_grant_binding_check;
