-- activity_project_id: the project of a events.activity row (ADR-0112, PJ1b).
-- Expand step only: the column is nullable with no default and no foreign key (a soft reference, like
-- resource_binding.connection_id), so the previous binary (N-1) still inserts rows without it; a null is
-- read as the Default project until the contract step. Copied from the event's ACL snapshot.
-- Qualify every object with the crate's schema (events.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE events.activity ADD COLUMN project_id uuid NULL;
-- Every project of a link event's conjunction (plan decision 14b); a reader must be a member of all of them.
ALTER TABLE events.activity ADD COLUMN acl_projects uuid[] NULL;
