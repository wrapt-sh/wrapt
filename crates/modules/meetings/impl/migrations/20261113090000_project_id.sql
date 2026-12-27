-- project_id: the home project of a meeting and of a series, and the import project preference
-- (ADR-0112, PJ4).
-- Expand step only: every column is nullable with no default, so the previous binary (N-1) still
-- inserts rows without it; a null is read as the Default project until the contract step (PJ8).
-- The foreign keys are separate later migrations (NOT VALID); user_pref.import_project_id is a
-- soft reference (a stale choice falls through to the person's memberships, plan decision 2).
-- Backfill is the batched meetings.project_backfill job, not SQL (ADR-0003).
-- Qualify every object with the crate's schema (meetings.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.meeting ADD COLUMN project_id uuid NULL;
ALTER TABLE meetings.series ADD COLUMN project_id uuid NULL;
ALTER TABLE meetings.user_pref ADD COLUMN import_project_id uuid NULL;
