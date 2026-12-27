-- create_plugins: install state of every plugin (ADR-0115, PL1b): marketplaces, plugins, their
-- versions and the permission approvals, and the first-party marketplace with every plugin of
-- `plugins.lock` recorded as installed and enabled. Expand only, own schema only, no triggers or
-- functions. A migration may not read another schema, so nothing is copied from
-- `projects.module_state` or the `<m>.enabled` settings: they stay where they are and nothing
-- visible changes (ADR-0115 section 8).
-- The list below is the lock's; `tests/migration.rs` compares the two. `plugin_version.manifest`
-- stays empty for first-party rows: the manifests are files in the repository, and the service
-- reads them from there.
-- Qualify every object with the crate's schema (plugins.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE plugins.marketplace (
    id text PRIMARY KEY CHECK (id ~ '^[a-z][a-z0-9-]{0,39}$'),
    url text NOT NULL,
    keys jsonb NOT NULL DEFAULT '[]'::jsonb,
    trust text NOT NULL CHECK (trust IN ('first-party', 'verified', 'unverified')),
    added_by uuid,
    added_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE plugins.plugin (
    id text PRIMARY KEY CHECK (id ~ '^[a-z0-9][a-z0-9-]{0,63}$'),
    marketplace_id text NOT NULL REFERENCES plugins.marketplace (id),
    tier text NOT NULL CHECK (tier IN ('native', 'service', 'content')),
    kind text NOT NULL CHECK (kind IN ('module', 'harness', 'skin', 'template-pack', 'skill-pack', 'connector', 'runner', 'provider')),
    installed_version text NOT NULL,
    pinned boolean NOT NULL DEFAULT false,
    state text NOT NULL DEFAULT 'enabled' CHECK (state IN ('enabled', 'disabled', 'maintenance', 'purged')),
    installed_by uuid,
    installed_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX plugin_marketplace_idx ON plugins.plugin (marketplace_id);

CREATE TABLE plugins.plugin_version (
    plugin_id text NOT NULL REFERENCES plugins.plugin (id),
    version text NOT NULL,
    "commit" text,
    sha256 text NOT NULL,
    manifest jsonb NOT NULL DEFAULT '{}'::jsonb,
    compat jsonb NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY (plugin_id, version)
);

CREATE TABLE plugins.approval (
    plugin_id text NOT NULL,
    version text NOT NULL,
    permissions jsonb NOT NULL,
    approved_by uuid,
    approved_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (plugin_id, version),
    FOREIGN KEY (plugin_id, version) REFERENCES plugins.plugin_version (plugin_id, version)
);

INSERT INTO plugins.marketplace (id, url, trust) VALUES ('first-party', 'repository:plugins.lock', 'first-party');

INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version, state)
SELECT id, 'first-party', 'native', 'module', version, 'enabled' FROM (VALUES
    ('shell', '0.1.0', '9c69724b7088e65b65ad508444e84ceb0508b42c81cf2af89f687f6391b146db'),
    ('notes', '0.1.0', '6723cfb77dbb2fd630aa207b9387300e4d0d518afe9d33071cded5fa0dcff054'),
    ('tasks', '0.1.0', '69acf9a0e8d247e5ebbaa6144b8cdd2b92affb44b1f757a30a319f9dd0670574'),
    ('loops', '0.1.0', '68c306dc0d2c151f76ff648059279735ae57e1fd0f101be0bf5269fb18b962e5'),
    ('threads', '0.1.0', 'ee3591fbdc90b8660ea92c03ebae654f5b035f86acfe07be2b48526ebc7f12ac'),
    ('meetings', '0.1.0', '72577ce70309f8229cdb0b9331eeaf29946e3c48be4b6a0b631da2259e3b33da'),
    ('crm', '0.1.0', '053ba4b2efa5013921069ac9d0ec5616aab364b31c59cab0a150e7f96d9b8f41'),
    ('analytics', '0.1.0', '248cc8f4ed8b4c23afd3956500bcfac8b013a5985c716382cf2fe8debd24f963'),
    ('ab-tests', '0.1.0', 'ec43518b535942b3b38af13558f2bc6af81be88df38e883207f86364c548b46e'),
    ('web-analytics', '0.1.0', '1998f879010f848d75759979ebe96f7d23d32cfc66a912811d8cf1a96cf27063'),
    ('product-analytics', '0.1.0', '72c6e06f56798c07778f66497cbb64622e0322c0cf0a6f44a25e6e32a3b0fbbd'),
    ('revenue', '0.1.0', 'ebab4e97893a5c9d038e02e5c7e3bb1c069966584e582215c3d63b5e741a053b'),
    ('boards', '0.1.0', 'a906fffdd8fb7c2376cc3c58f9a1a80dd7d650529a325d820823df0168d96fcc'),
    ('campaigns', '0.1.0', 'dfab884a7518b30334ba3912ea3ed535ccc4811061941828a6985da174650bdd'),
    ('mail', '0.1.0', 'cb621d9579d40348e267516c075929650f1670c411a84b56e04fb35b34cb2339')
) AS lock (id, version, sha256);

INSERT INTO plugins.plugin_version (plugin_id, version, sha256)
SELECT id, version, sha256 FROM (VALUES
    ('shell', '0.1.0', '9c69724b7088e65b65ad508444e84ceb0508b42c81cf2af89f687f6391b146db'),
    ('notes', '0.1.0', '6723cfb77dbb2fd630aa207b9387300e4d0d518afe9d33071cded5fa0dcff054'),
    ('tasks', '0.1.0', '69acf9a0e8d247e5ebbaa6144b8cdd2b92affb44b1f757a30a319f9dd0670574'),
    ('loops', '0.1.0', '68c306dc0d2c151f76ff648059279735ae57e1fd0f101be0bf5269fb18b962e5'),
    ('threads', '0.1.0', 'ee3591fbdc90b8660ea92c03ebae654f5b035f86acfe07be2b48526ebc7f12ac'),
    ('meetings', '0.1.0', '72577ce70309f8229cdb0b9331eeaf29946e3c48be4b6a0b631da2259e3b33da'),
    ('crm', '0.1.0', '053ba4b2efa5013921069ac9d0ec5616aab364b31c59cab0a150e7f96d9b8f41'),
    ('analytics', '0.1.0', '248cc8f4ed8b4c23afd3956500bcfac8b013a5985c716382cf2fe8debd24f963'),
    ('ab-tests', '0.1.0', 'ec43518b535942b3b38af13558f2bc6af81be88df38e883207f86364c548b46e'),
    ('web-analytics', '0.1.0', '1998f879010f848d75759979ebe96f7d23d32cfc66a912811d8cf1a96cf27063'),
    ('product-analytics', '0.1.0', '72c6e06f56798c07778f66497cbb64622e0322c0cf0a6f44a25e6e32a3b0fbbd'),
    ('revenue', '0.1.0', 'ebab4e97893a5c9d038e02e5c7e3bb1c069966584e582215c3d63b5e741a053b'),
    ('boards', '0.1.0', 'a906fffdd8fb7c2376cc3c58f9a1a80dd7d650529a325d820823df0168d96fcc'),
    ('campaigns', '0.1.0', 'dfab884a7518b30334ba3912ea3ed535ccc4811061941828a6985da174650bdd'),
    ('mail', '0.1.0', 'cb621d9579d40348e267516c075929650f1670c411a84b56e04fb35b34cb2339')
) AS lock (id, version, sha256);
