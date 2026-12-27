-- note_purge_claim_check_validate: checks the rows that exist against the check added NOT VALID in
-- 20261201130000. The column is new, so every row satisfies it. VALIDATE takes only a share-update-exclusive
-- lock, so reads and writes go on.
-- Qualify every object with the crate's schema (notes.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

ALTER TABLE notes.note VALIDATE CONSTRAINT note_purge_claim_check;
