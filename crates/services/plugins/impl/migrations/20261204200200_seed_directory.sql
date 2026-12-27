-- seed_directory: the Directory plugin (ADR-0126) recorded as installed and enabled on every
-- installation, the way `create_plugins` recorded the first modules, so an existing instance
-- behaves as before. Expand only, own schema only, idempotent. The hash is the manifest's in
-- `plugins.lock` when this migration was written; `tests/migration.rs` compares the plugin and
-- version sets with the lock, not the hash.
-- Qualify every object with the crate's schema (plugins.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version, state)
VALUES ('directory', 'first-party', 'native', 'module', '0.1.0', 'enabled')
ON CONFLICT (id) DO NOTHING;

INSERT INTO plugins.plugin_version (plugin_id, version, sha256)
VALUES ('directory', '0.1.0', 'e771e049a155fc9927f27a203be44050c39bb7d5e92d5526ba9db936596527e9')
ON CONFLICT (plugin_id, version) DO NOTHING;
