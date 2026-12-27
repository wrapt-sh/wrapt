-- project_fk_validate: checks the rows that exist against the foreign keys added NOT VALID in the
-- previous migration (ADR-0112, PJ5). Every existing row has a null project_id (the backfill runs
-- later, in the migrate job, and writes only the first project), so the check takes a
-- share-update-exclusive lock only and cannot fail.
-- Qualify every object with the crate's schema (boards.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE boards.board VALIDATE CONSTRAINT board_project_fk;
ALTER TABLE boards.folder VALIDATE CONSTRAINT folder_project_fk;
