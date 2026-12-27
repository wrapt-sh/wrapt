-- demo_record: the tags of the demo dataset (OS6f, ADR-0120 section 7). One row per meeting the
-- demo seeder created: `slug` names the fixture, `entity_key` the meeting (`M-n`), `kind` which
-- record, `version` is the meeting's version right after the seeder wrote it. A removal deletes a
-- meeting (the module's own delete, which leaves the tombstone) only while its version still
-- equals the tag's and no legal hold applies. `doc_seq` is the collaborative-document sequence
-- where a module has one (null in Meetings). The table holds no personal data. Expand only: an
-- older release neither reads nor writes it (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE meetings.demo_record (
    slug text PRIMARY KEY,
    entity_key text NOT NULL,
    kind text NOT NULL,
    version bigint NOT NULL,
    doc_seq bigint,
    created_at timestamptz NOT NULL
);
