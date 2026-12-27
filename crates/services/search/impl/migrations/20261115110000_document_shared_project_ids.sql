-- document_shared_project_ids: the projects a search.document row's entity is shared with
-- (ADR-0112, PJ4S). Expand step only: NOT NULL with a constant default (metadata-only), so the
-- previous binary (N-1) still inserts rows without it and reads `{}`. A soft reference, no foreign
-- key. Filled at indexing from graph.entity; the GIN index is a separate migration.
-- Qualify every object with the crate's schema (search.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE search.document ADD COLUMN shared_project_ids uuid[] NOT NULL DEFAULT '{}';
