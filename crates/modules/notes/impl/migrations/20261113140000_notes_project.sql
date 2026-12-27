-- notes_project: the project of a note space and of a note (ADR-0112, PJ3). Expand step only:
-- nullable columns with no default, so the previous binary (N-1) still inserts rows without them
-- (a compatibility trigger stamps the project, see 20261113140010). A note carries its space's
-- project (denormalised for the visibility predicate). The foreign keys are NOT VALID: new and
-- updated rows are checked, existing rows (null until the backfill) are not; the contract step
-- (PJ8) validates them. The projects schema is created by a migrator that runs before this one.
-- Qualify every object with the crate's schema (notes.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE notes.space ADD COLUMN project_id uuid NULL;
ALTER TABLE notes.note ADD COLUMN project_id uuid NULL;

ALTER TABLE notes.space
    ADD CONSTRAINT space_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE notes.note
    ADD CONSTRAINT note_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
