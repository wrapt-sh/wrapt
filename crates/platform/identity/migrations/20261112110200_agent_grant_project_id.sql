-- agent_grant_project_id: the project of a identity.agent_grant row (ADR-0112, PJ1b).
-- Expand step only: the column is nullable with no default and no foreign key (a soft reference, like
-- resource_binding.connection_id), so the previous binary (N-1) still inserts rows without it; a null is
-- read as the Default project until the contract step. Set when a grant is bound to one project.
-- Qualify every object with the crate's schema (identity.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity.agent_grant ADD COLUMN project_id uuid NULL;
