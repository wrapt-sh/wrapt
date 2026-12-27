-- demo_record: the tags of the demo dataset (OS6f, ADR-0120 section 7). One row per page the demo
-- seeder created: `slug` names the fixture, `entity_key` the page (`N-n`), `version` is the page's
-- version right after the seeder wrote it and `doc_seq` its collaborative-document sequence
-- (the newest update or snapshot, which moves on every edit before the projection bumps the
-- version). A removal trashes a page only while both still match. The table holds no personal
-- data. It carries the purge fence's statement guard like every other Notes table. Expand only: an
-- older release neither reads nor writes it (ADR-0003, N-1).
-- Qualify every object with the crate's schema (notes.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE notes.demo_record (
    slug text PRIMARY KEY,
    entity_key text NOT NULL,
    kind text NOT NULL,
    version bigint NOT NULL,
    doc_seq bigint,
    created_at timestamptz NOT NULL
);

CREATE TRIGGER purge_fence_guard_demo_record BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.demo_record
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
