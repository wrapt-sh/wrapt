-- note_purge_claim: a durable claim on a page being purged (database audit P2, plan db-notes-purge-claim).
-- The purge claims the page in a short transaction, erases its files with no transaction open, then deletes
-- the rows. A claimed page is hidden like trash and cannot be restored. Expand only: a nullable column with
-- no default is metadata only, and an older release neither reads nor writes it. The check is added NOT VALID
-- (the next migrations validate it): a release without the claim logic that restores a claimed row would clear
-- `deleted_at`, which the check refuses, so the row stays claimed and the next sweep finishes it.
-- Qualify every object with the crate's schema (notes.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE notes.note ADD COLUMN purge_claimed_at timestamptz;
ALTER TABLE notes.note
    ADD CONSTRAINT note_purge_claim_check CHECK (purge_claimed_at IS NULL OR deleted_at IS NOT NULL) NOT VALID;
