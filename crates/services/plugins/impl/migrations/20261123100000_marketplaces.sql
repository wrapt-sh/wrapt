-- marketplaces: git marketplaces for plugins (ADR-0115 section 5, PL3b). Expand only, own schema
-- only: columns on `plugins.marketplace` for the source, the verified index and its signature
-- state, and `plugins.pending_build`, the record of a native plugin that needs an admin build.
-- Nothing is dropped or renamed; the first-party row keeps its values (the defaults fit it).
-- Qualify every object with the crate's schema (plugins.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE plugins.marketplace
    ADD COLUMN subdir text NOT NULL DEFAULT '',
    ADD COLUMN ref_name text,
    ADD COLUMN name text,
    ADD COLUMN description text,
    ADD COLUMN owner jsonb,
    ADD COLUMN signed boolean NOT NULL DEFAULT false,
    ADD COLUMN index jsonb NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN index_commit text,
    ADD COLUMN refreshed_at timestamptz,
    ADD COLUMN removed_at timestamptz;

CREATE TABLE plugins.pending_build (
    plugin_id text NOT NULL,
    version text NOT NULL,
    marketplace_id text NOT NULL REFERENCES plugins.marketplace (id),
    "commit" text NOT NULL,
    sha256 text NOT NULL,
    manifest jsonb NOT NULL DEFAULT '{}'::jsonb,
    requested_by uuid,
    requested_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (plugin_id, version, marketplace_id)
);
