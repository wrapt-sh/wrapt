-- proposal_project_id: the destination project of a shell.proposal row (ADR-0112, Projects FU2).
-- Expand step only: the column is nullable with no default and no foreign key (a soft reference, like
-- shell.inbox_item.project_id), so the previous binary (N-1) still inserts rows without it; a null is
-- read as the Default project until the contract step. Set at propose time from the target's project
-- or the named one; the resumable backfill job fills older rows.
-- Qualify every object with the crate's schema (shell.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE shell.proposal ADD COLUMN project_id uuid NULL;
