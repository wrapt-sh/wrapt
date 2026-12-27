-- merge: the merge record, the deal tombstone pointer and the change-time column of the exports (CC6 D6, D8, D15, ADR-0082).
-- Qualify every object with the crate's schema (crm.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- One row per merge: both rows as they were, the ids moved per table and the caller's choices.
-- An admin can rebuild from it for 90 days; the daily maintenance job deletes older rows (D8).
CREATE TABLE crm.merge_record (
    id uuid PRIMARY KEY,
    entity text NOT NULL CHECK (entity IN ('company', 'person')),
    from_id uuid NOT NULL,
    into_id uuid NOT NULL,
    snapshot jsonb NOT NULL,
    moved jsonb NOT NULL,
    choices jsonb NOT NULL,
    actor uuid NOT NULL REFERENCES identity."user" (id),
    at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX merge_record_from ON crm.merge_record (from_id);
CREATE INDEX merge_record_into ON crm.merge_record (into_id);
CREATE INDEX merge_record_at ON crm.merge_record (at);

-- A deal merged into another deal of the survivor keeps a pointer to it, so deal reads and
-- writers resolve it without the graph (D6, D5a, D9).
-- The CRM tables are small (no deployed environment holds CRM data yet, ADR-0092), the new
-- column is NULL in every row and no deal can be 'merged' before this release brings merges, so
-- the foreign key, the CHECK scan and the partial indexes (only merged rows) take no long lock;
-- lock_timeout and statement_timeout above bound them.
-- squawk-ignore adding-foreign-key-constraint
ALTER TABLE crm.deal ADD COLUMN merged_into_id uuid REFERENCES crm.deal (id);
ALTER TABLE crm.deal
    -- squawk-ignore constraint-missing-not-valid
    ADD CONSTRAINT deal_merged_into_check CHECK ((status = 'merged') = (merged_into_id IS NOT NULL));
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX deal_merged_into ON crm.deal (merged_into_id) WHERE merged_into_id IS NOT NULL;
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX company_merged_into ON crm.company (merged_into_id) WHERE merged_into_id IS NOT NULL;
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX person_merged_into ON crm.person (merged_into_id) WHERE merged_into_id IS NOT NULL;

-- Change time for the person-key export (D15): greatest(person.updated_at, person_email.created_at).
-- The domain, account and field-source exports already have a change time
-- (company_domain.created_at, company_account.updated_at, field_source.applied_at).
ALTER TABLE crm.person_email ADD COLUMN created_at timestamptz NOT NULL DEFAULT now();
