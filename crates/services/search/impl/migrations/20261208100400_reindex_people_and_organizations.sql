-- reindex_people_and_organizations: release R2 of the Directory (ADR-0126 section 15) moves the
-- search documents of people and companies from the CRM's provider (module `crm`) to the
-- Directory's (module `directory`). The documents have the same content, but the module is part
-- of each document's hash, so a re-index replaces them. Marking the two kinds as not completed
-- makes the five-minute `search.backfill.missing` run take them again; it replaces one entity's
-- documents in one transaction, so a person never leaves the search, and until it reaches an
-- entity the old documents keep answering. Data only, no schema change (ADR-0003, N-1: release
-- R1 ignores the mark and rewrites a document with its own module on the next change).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

UPDATE search.backfill SET completed_at = NULL, updated_at = clock_timestamp()
WHERE kind IN ('person', 'company') AND run_id IS NULL;
