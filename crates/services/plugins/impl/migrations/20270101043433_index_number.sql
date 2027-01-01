-- The number of a marketplace's index and the hash of the file it came from. A signed index that
-- has a lower number than the stored one is refused, and so is another one with the same number.
-- Empty for what was read before. Expand only: nullable columns, no default, no rewrite; the
-- previous release neither reads nor writes them.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE plugins.marketplace
    ADD COLUMN serial bigint,
    ADD COLUMN index_sha256 text;
