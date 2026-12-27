-- media_bundle: packaged media bundles and grant revocation (CC3 plan D2, D3, D4).
-- Qualify every object with the crate's schema (files.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- A bundle is one files.object row that stands for every key under its `key`, a prefix ending
-- in '/': the HLS playlists, segments, sprites and peaks of one packaged recording part. Its
-- identity under the owner is `ingest_ref` (`media/v1/<name>`), so packaging is idempotent.
-- Constant default: no table rewrite.
ALTER TABLE files.object ADD COLUMN bundle boolean NOT NULL DEFAULT false;

-- What the packaging learned (probe, segment count, which tracks exist); set when ready.
ALTER TABLE files.object ADD COLUMN bundle_meta jsonb;

-- Grants issued before `revoked_before` for exactly this prefix are refused by the origin. The
-- primary key is the lookup index; a row is never deleted (a later revocation raises the time).
CREATE TABLE files.media_revocation (
    prefix text PRIMARY KEY,
    revoked_before timestamptz NOT NULL,
    updated_at timestamptz NOT NULL
);
