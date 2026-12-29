-- document_openers: which plugins open a search.document row of a person or a company (ADR-0126
-- section 9), the same list as graph.entity.openers: one `plugin/module/class` per opener, null for
-- a document that was not told them (it follows the CRM's rule). `plain` marks a document with a
-- name and what other plugins state, which gives way to one with what the CRM adds. Expand step
-- only: nullable, and NOT NULL with a constant default (metadata-only), so the previous binary
-- (N-1) still inserts rows without them.
--
-- The last statement has people and companies indexed again (as 20261208100400 did): the
-- five-minute `search.backfill.missing` run takes the two kinds and replaces one contact's documents
-- at a time; until it reaches a contact, the old documents keep answering by the CRM's rule.
-- Qualify every object with the crate's schema (search.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE search.document
    ADD COLUMN openers text[],
    ADD COLUMN plain boolean NOT NULL DEFAULT false;

UPDATE search.backfill SET completed_at = NULL, updated_at = clock_timestamp()
WHERE kind IN ('person', 'company') AND run_id IS NULL;
