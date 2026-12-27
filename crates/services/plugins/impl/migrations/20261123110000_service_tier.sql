-- service_tier: state of service-tier plugins (ADR-0115 sections 2 and 7, PL8). Expand only, own
-- schema only: a generation counter on `plugins.plugin` that every revocation bumps, the link of a
-- plugin to its token (an identity service account) and signing secret, the webhook delivery log,
-- `plugins.plugin_data` (namespaced JSON documents with project scope) and the last health check.
-- Nothing is dropped or renamed; the new column has a default, so statements written for the
-- previous release (which know nothing of it) keep working.
-- Qualify every object with the crate's schema (plugins.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE plugins.plugin
    ADD COLUMN service_generation bigint NOT NULL DEFAULT 0;

-- The token of a service plugin. The token itself lives in identity (a service account); this row
-- links the account to the plugin, so the plugin id of a request comes from here and never from
-- the request body. `generation` is the plugin's `service_generation` when the token was minted:
-- a delivery or proxied call re-checks it. `signing_secret_ref` names the vault entry of the
-- webhook signing secret (ADR-0015); the secret is never stored here.
CREATE TABLE plugins.service_credential (
    service_account_id uuid PRIMARY KEY,
    plugin_id text NOT NULL REFERENCES plugins.plugin (id),
    token_prefix text NOT NULL,
    signing_secret_ref text,
    generation bigint NOT NULL,
    created_by uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    revoked_at timestamptz
);
CREATE UNIQUE INDEX service_credential_token_prefix_idx
    ON plugins.service_credential (token_prefix);
-- At most one live token per plugin.
CREATE UNIQUE INDEX service_credential_live_idx
    ON plugins.service_credential (plugin_id) WHERE revoked_at IS NULL;

-- One webhook delivery of one event to one plugin. Rows are kept 30 days after they settle
-- (ADR-0006); `settled_at` is what the retention sweep reads. `event_id` is the event's id (a
-- reference, not a copy: no payload is stored), unique per plugin, so enqueueing is idempotent.
-- `generation` is the plugin's `service_generation` at enqueue time.
CREATE TABLE plugins.webhook_delivery (
    id uuid PRIMARY KEY,
    plugin_id text NOT NULL REFERENCES plugins.plugin (id),
    event_id uuid NOT NULL,
    event_type text NOT NULL,
    status text NOT NULL DEFAULT 'pending' CHECK (status IN (
        'pending', 'delivered', 'retrying', 'dead', 'cancelled', 'cancelled_unauthorized')),
    attempts bigint NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at timestamptz,
    last_status bigint,
    last_error text CHECK (char_length(last_error) <= 1000),
    generation bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    settled_at timestamptz,
    UNIQUE (plugin_id, event_id)
);
CREATE INDEX webhook_delivery_plugin_status_idx
    ON plugins.webhook_delivery (plugin_id, status, created_at DESC);
CREATE INDEX webhook_delivery_due_idx
    ON plugins.webhook_delivery (next_attempt_at) WHERE status IN ('pending', 'retrying');
CREATE INDEX webhook_delivery_settled_idx
    ON plugins.webhook_delivery (settled_at) WHERE settled_at IS NOT NULL;

-- Documents of service plugins (PL8 D7, amendment A3). Every statement filters on `plugin_id` and
-- `project_id`; there is no foreign key to the projects schema (ADR-0003). `data_class` is the
-- class the manifest declared for the collection; `subject_user_id` lets a plugin attach a
-- document to one person for access, erasure and retention (C15).
CREATE TABLE plugins.plugin_data (
    plugin_id text NOT NULL REFERENCES plugins.plugin (id),
    project_id uuid NOT NULL,
    collection text NOT NULL CHECK (collection ~ '^[a-z0-9_.-]{1,64}$'),
    key text NOT NULL CHECK (key ~ '^[a-z0-9_.-]{1,64}$'),
    doc jsonb NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    subject_user_id uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (plugin_id, project_id, collection, key),
    CHECK (octet_length(doc::text) <= 262144)
);
CREATE INDEX plugin_data_subject_idx
    ON plugins.plugin_data (subject_user_id) WHERE subject_user_id IS NOT NULL;
CREATE INDEX plugin_data_updated_idx
    ON plugins.plugin_data (plugin_id, project_id, collection, updated_at);

-- The last health check of a service plugin and what the last tool refresh found.
CREATE TABLE plugins.service_health (
    plugin_id text PRIMARY KEY REFERENCES plugins.plugin (id),
    status text NOT NULL DEFAULT 'unknown' CHECK (status IN ('unknown', 'healthy', 'unhealthy')),
    checked_at timestamptz,
    last_error text CHECK (char_length(last_error) <= 1000),
    consecutive_failures bigint NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    tools_refreshed_at timestamptz,
    warnings jsonb NOT NULL DEFAULT '[]'::jsonb
);
