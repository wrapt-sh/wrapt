-- demo_record: the tags of the demo dataset (OS6f, ADR-0120 section 7). One row per board the demo
-- seeder created: `slug` names the fixture, `entity_key` the board (`B-n`), `version` is the
-- board's version right after the seeder wrote it and `doc_seq` the document sequence it held
-- (the board row's `doc_seq` moves on every collaborative edit, before the projection may bump
-- the version). A removal trashes a board only while the version is unchanged and the document
-- sequence has not moved past the tag. The table holds no personal data. Expand only: an older
-- release neither reads nor writes it (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE boards.demo_record (
    slug text PRIMARY KEY,
    entity_key text NOT NULL,
    kind text NOT NULL,
    version bigint NOT NULL,
    doc_seq bigint,
    created_at timestamptz NOT NULL
);
