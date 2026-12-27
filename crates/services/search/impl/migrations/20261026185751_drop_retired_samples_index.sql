-- drop_retired_samples_index: remove the search index of the retired Samples module.
-- Qualify every object with the crate's schema (search.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The Samples module was removed. Its search provider is gone, so the
-- index cleanup can no longer reach these rows, and they would keep answering searches for samples
-- that now resolve as unavailable. Search owns them, so search deletes them. Fresh databases have
-- none of these rows.
DELETE FROM search.document WHERE module = 'samples';
DELETE FROM search.entity_state WHERE kind = 'sample';
DELETE FROM search.backfill WHERE kind = 'sample';
