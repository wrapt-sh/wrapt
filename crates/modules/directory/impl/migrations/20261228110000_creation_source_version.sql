-- creation_source_version: the version of a creation source's switch, for the precondition of a
-- change (ADR-0126 section 6, ADR-0004). Expand only: one column with a constant default (no
-- table rewrite), which the previous release neither reads nor writes (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE directory.creation_source
    ADD COLUMN version bigint NOT NULL DEFAULT 1;
