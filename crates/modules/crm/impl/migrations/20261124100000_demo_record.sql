-- demo_record: the tags of the demo dataset (OS6f, ADR-0120 section 7). One row per record the
-- demo seeder created (company, deal or person): `slug` names the fixture, `entity_key` the record
-- (`C-n`, `D-n`, `P-n`), `kind` which of the three, `version` is the record's version right after
-- the seeder wrote it. A removal deletes a record only while its version still equals the tag's.
-- `doc_seq` is the collaborative-document sequence where a module has one (null in CRM). The table
-- holds no personal data. Expand only: an older release neither reads nor writes it (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE crm.demo_record (
    slug text PRIMARY KEY,
    entity_key text NOT NULL,
    kind text NOT NULL,
    version bigint NOT NULL,
    doc_seq bigint,
    created_at timestamptz NOT NULL
);
