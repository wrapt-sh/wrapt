-- plugin_prefs: one person's small settings for a plugin's screens, such as a sidebar width (PL2,
-- ADR-0115). Keyed by the person, the plugin id and a key; the value is JSON of at most 16 KiB
-- (the service checks the size, the table checks the key's shape). Qualify every object with the
-- crate's schema (ADR-0003). Personal data: exported and erased with the person (ADR-0019).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE identity.plugin_prefs (
    user_id uuid NOT NULL REFERENCES identity."user" (id) ON DELETE CASCADE,
    plugin_id text NOT NULL CHECK (char_length(plugin_id) BETWEEN 1 AND 64),
    key text NOT NULL CHECK (key ~ '^[a-z0-9_.-]{1,64}$'),
    value jsonb NOT NULL,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (user_id, plugin_id, key)
);
