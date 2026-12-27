-- entity_shared_project_ids: the other projects a graph entity is shared with (ADR-0112, PJ4S:
-- meetings shared with other projects). Expand step only: the column is NOT NULL with a constant
-- default (a metadata-only change on Postgres 11+), so the previous binary (N-1) still inserts rows
-- without it and reads `{}`. Written only by `Graph::set_shared_projects`; the home project stays in
-- `project_id`. A soft reference, no foreign key. The GIN index is a separate migration.
-- Qualify every object with the crate's schema (graph.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE graph.entity ADD COLUMN shared_project_ids uuid[] NOT NULL DEFAULT '{}';
