-- integrations: the integrations service's tables (ADR-0015, SV3 plan 2026-10-26 D4).
-- Connections to external providers, their envelope-encrypted versioned credentials, stored webhook
-- deliveries, per-stream sync cursors and the per-provider circuit breaker.
-- Qualify every object with the crate's schema (integrations.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE integrations.connection (
    id uuid PRIMARY KEY,                                  -- UUIDv7
    provider text NOT NULL,
    scope_kind text NOT NULL CHECK (scope_kind IN ('org', 'user')),
    -- The owner of a user connection. No foreign key: a module never references another module's
    -- table (ADR-0002); erasure deletes the user's connections itself (D24).
    owner_user_id uuid,
    external_account_id text NOT NULL,
    display_name text NOT NULL,
    granted_scopes text[] NOT NULL DEFAULT '{}',
    status text NOT NULL CHECK (status IN ('active', 'needs_reauth', 'paused', 'revoked', 'error', 'expired')),
    status_detail text,
    last_error text,
    expires_at timestamptz,
    config jsonb NOT NULL DEFAULT '{}',                   -- non-secret connect input (a base URL, a source key)
    metadata jsonb NOT NULL DEFAULT '{}',                 -- provider facts (GitHub installation, repositories)
    webhook_token text UNIQUE,                            -- endpoint token in /v1/<provider>/<token>; not a secret
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK ((scope_kind = 'user') = (owner_user_id IS NOT NULL))
);
CREATE UNIQUE INDEX connection_identity ON integrations.connection
    (provider, scope_kind, COALESCE(owner_user_id, '00000000-0000-0000-0000-000000000000'), external_account_id);
CREATE INDEX connection_owner_user_id ON integrations.connection (owner_user_id);

CREATE TABLE integrations.credential (
    id uuid PRIMARY KEY,                                  -- also part of the AEAD associated data
    connection_id uuid NOT NULL REFERENCES integrations.connection (id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('oauth', 'oauth_refresh', 'api_key', 'app_installation', 'webhook_secret', 'pool_credential')),
    -- squawk-ignore prefer-bigint-over-int
    version integer NOT NULL,                             -- per (connection, kind), from 1
    active boolean NOT NULL,
    ciphertext bytea NOT NULL,                            -- AES-256-GCM under the DEK, tag appended
    nonce bytea NOT NULL,
    wrapped_dek bytea NOT NULL,                           -- the DEK under the key provider's key
    kms_key_arn text NOT NULL,                            -- the provider's key reference (`local:<digest>`)
    -- squawk-ignore prefer-bigint-over-int
    enc_version integer NOT NULL,                         -- layout of the envelope; 1
    access_expires_at timestamptz,
    refresh_expires_at timestamptz,
    created_at timestamptz NOT NULL,
    deactivated_at timestamptz,
    UNIQUE (connection_id, kind, version)
);
CREATE INDEX credential_active_by_kind ON integrations.credential (connection_id, kind) WHERE active;
CREATE INDEX credential_active_expiry ON integrations.credential (access_expires_at) WHERE active;
CREATE INDEX credential_deactivated_at ON integrations.credential (deactivated_at) WHERE NOT active;

CREATE TABLE integrations.webhook_delivery (
    id uuid PRIMARY KEY,
    provider text NOT NULL,
    connection_id uuid REFERENCES integrations.connection (id) ON DELETE SET NULL,
    dedupe_key text NOT NULL,
    event_type text NOT NULL,
    resource_id text NOT NULL,
    status text NOT NULL CHECK (status IN ('received', 'processed', 'ignored', 'failed')),
    detail text,
    headers jsonb NOT NULL,
    payload jsonb NOT NULL,
    received_at timestamptz NOT NULL,
    processed_at timestamptz,
    UNIQUE (provider, dedupe_key)
);
CREATE INDEX webhook_delivery_received_at ON integrations.webhook_delivery (received_at);

CREATE TABLE integrations.sync_cursor (
    connection_id uuid NOT NULL REFERENCES integrations.connection (id) ON DELETE CASCADE,
    stream text NOT NULL,
    cursor jsonb,
    status text NOT NULL CHECK (status IN ('idle', 'running', 'paused', 'error')),
    mode text CHECK (mode IN ('backfill', 'reconcile', 'incremental')),
    run_started_at timestamptz,                           -- the run's watermark, kept across continuations
    revision bigint NOT NULL DEFAULT 0,                   -- compare-and-set of a page's commit
    last_run_at timestamptz,
    last_success_at timestamptz,
    last_error text,
    reconciled_at timestamptz,
    PRIMARY KEY (connection_id, stream)
);

CREATE TABLE integrations.provider_state (
    provider text PRIMARY KEY,
    -- squawk-ignore prefer-bigint-over-int
    consecutive_failures integer NOT NULL,
    open_until timestamptz,
    degraded_since timestamptz,
    -- squawk-ignore prefer-bigint-over-int
    open_count integer NOT NULL DEFAULT 0,                -- re-opens in a row, for the doubling cool-down
    updated_at timestamptz NOT NULL
);
