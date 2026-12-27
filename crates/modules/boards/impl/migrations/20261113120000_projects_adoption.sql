-- projects_adoption: Boards adopts platform projects (ADR-0112, PJ5). Expand only. A board and a
-- folder each carry `project_id`. Both columns are nullable, so the previous release (N-1) still
-- inserts; the migrate job `boards.projects_backfill` fills the rows that exist with the first
-- project ("Default", the fixed id of the registry's first migration), and N writes it on every
-- insert. A null is read as the first project until the contract step. Members, versions, the
-- item index, agent edits and the document tables inherit the project of their board and have no
-- column of their own; `boards.user_shortcut` stays workspace-level (per person).
-- Qualify every object with the crate's schema (boards.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE boards.board ADD COLUMN project_id uuid NULL;
ALTER TABLE boards.folder ADD COLUMN project_id uuid NULL;
