-- project_fk: foreign keys from boards.board.project_id and boards.folder.project_id to
-- projects.project(id) (ADR-0112 "Scoping", PJ5). NOT VALID: new and updated rows are checked at
-- once; the next migration validates the rows that exist. The projects schema is created by a
-- migrator that runs before this one.
-- Qualify every object with the crate's schema (boards.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE boards.board
    ADD CONSTRAINT board_project_fk FOREIGN KEY (project_id)
    REFERENCES projects.project (id) NOT VALID;
ALTER TABLE boards.folder
    ADD CONSTRAINT folder_project_fk FOREIGN KEY (project_id)
    REFERENCES projects.project (id) NOT VALID;
