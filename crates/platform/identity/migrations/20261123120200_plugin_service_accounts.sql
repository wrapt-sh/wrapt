-- plugin_service_accounts: the token of a service-tier plugin is a service account with a plugin
-- marker, a stored data-class set and a stored project set (PL8 amendment A1, ADR-0115). Expand
-- only: three nullable or defaulted columns; code of the previous release ignores them and never
-- creates such an account. `plugin_id` is set by core when the plugin is installed, never from a
-- request. A plugin account is resolved on the public listener by its own token prefix and is
-- never cached: every request reads these columns again, so narrowing is effective at once.
-- Qualify every object with the crate's schema (identity.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity.service_account
    ADD COLUMN plugin_id text,
    ADD COLUMN data_classes text[] NOT NULL DEFAULT '{}',
    ADD COLUMN project_ids uuid[] NOT NULL DEFAULT '{}';

-- At most one live account per plugin. The column is new and every row is NULL, so the index is
-- built over an empty set of keys on a small table; a concurrent build would need a separate
-- migration outside a transaction, for no gain.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX service_account_plugin_live_idx
    ON identity.service_account (plugin_id) WHERE plugin_id IS NOT NULL AND revoked_at IS NULL;

-- A plugin that asks for no module scope still gets a token (events and its own data), so the
-- "at least one scope" rule becomes "at least one scope unless it is a plugin account". Every
-- existing row has a scope, so the new check is added NOT VALID and validated by the next
-- migration; the old check is dropped in the same transaction (it is replaced by a strictly wider
-- one, so no existing client loses a guarantee it relied on).
-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.service_account DROP CONSTRAINT service_account_scopes_check;
ALTER TABLE identity.service_account
    ADD CONSTRAINT service_account_scopes_or_plugin_check
        CHECK (plugin_id IS NOT NULL OR cardinality(scopes) >= 1) NOT VALID;
