-- Database audit P4 (plan 2026-12-02-db-external-calls-rest, D4): a board purge commits a claim with
-- a lease before it erases the board's files, so no transaction stays open across the object-store
-- calls. A claimed board is committed to its purge: it cannot be restored and an expired claim is
-- taken over. A thumbnail obligation recorded by a privacy erasure carries the erasure request, so
-- a retried erasure finds it again.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE boards.board
    ADD COLUMN purge_claim uuid NULL,
    ADD COLUMN purge_claim_until timestamptz NULL;

ALTER TABLE boards.thumbnail_retirement
    ADD COLUMN erasure_request uuid NULL;
