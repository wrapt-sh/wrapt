-- meeting_shared_project_ids: the local mirror of `meeting_project` (ADR-0112, PJ4S), so the
-- Meetings predicate and list filter need no join. Expand step only: NOT NULL with a constant
-- default (metadata-only on Postgres 11+), so the previous binary (N-1) still inserts rows without
-- it and reads `{}`. The GIN index is a separate migration.
-- Qualify every object with the crate's schema (meetings.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.meeting ADD COLUMN shared_project_ids uuid[] NOT NULL DEFAULT '{}';
