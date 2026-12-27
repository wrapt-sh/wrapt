-- project_fk: the foreign keys from meetings.meeting.project_id and meetings.series.project_id to
-- projects.project(id) (ADR-0112, PJ4). NOT VALID: existing rows (null, read as Default until the
-- contract step) are not checked, new and updated rows are. VALIDATE CONSTRAINT runs in a later
-- migration once the backfill has set every row. The projects schema is created by another migrator
-- that runs before meetings (crates/platform/db/migrators.toml).
-- Qualify every object with the crate's schema (meetings.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.meeting
    ADD CONSTRAINT meeting_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE meetings.series
    ADD CONSTRAINT series_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
