-- auth_providers: the sign-in provider registry and generic OIDC (OS6b, ADR-0120 sections 3 to 5).
-- Expand only (ADR-0003): new tables; three nullable `provider_id` columns (no default, no
-- constraint, so no rewrite); the `sign_in_method` check of `session` and `desktop_login` is replaced
-- by a strictly wider one that also accepts 'oidc' (NOT VALID, validated by the next migration).
-- Readers of 'oidc' ship in the same release as the writer, which stays dormant until an admin creates
-- an OIDC provider. Qualify every object with the crate's schema (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- One row per sign-in provider. `enabled` is three-valued: NULL follows the configuration
-- (`[identity.google]`, `[identity.password] enabled`), true and false are an admin's explicit choice.
-- A `credential_source = 'config'` row takes its issuer, client id and secret from the configuration on
-- every request; they are never copied here. `revision` is bumped by every change (If-Match).
-- Holds no personal data (ADR-0019).
CREATE TABLE identity.auth_provider (
    id uuid PRIMARY KEY,
    slug text NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9]([a-z0-9-]{0,38}[a-z0-9])?$'),
    kind text NOT NULL CHECK (kind IN ('password', 'oidc')),
    preset text CHECK (preset = 'google'),
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 100),
    issuer_url text CHECK (issuer_url IS NULL OR char_length(issuer_url) <= 2048),
    client_id text CHECK (client_id IS NULL OR char_length(client_id) BETWEEN 1 AND 512),
    scopes text[] NOT NULL DEFAULT ARRAY['openid', 'email', 'profile']::text[],
    enabled boolean,
    trusted_for_email boolean NOT NULL DEFAULT false,
    display_order bigint NOT NULL DEFAULT 100,
    credential_source text NOT NULL DEFAULT 'database' CHECK (credential_source IN ('config', 'database')),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision >= 1),
    created_by uuid REFERENCES identity."user" (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    -- A password provider has no issuer, client or preset.
    CONSTRAINT auth_provider_password_shape CHECK (
        kind <> 'password' OR (issuer_url IS NULL AND client_id IS NULL AND preset IS NULL)
    ),
    -- A database-sourced OIDC provider names its issuer and client; a config-sourced one has neither here.
    CONSTRAINT auth_provider_oidc_shape CHECK (
        kind <> 'oidc'
        OR (credential_source = 'database' AND issuer_url IS NOT NULL AND client_id IS NOT NULL)
        OR (credential_source = 'config' AND issuer_url IS NULL AND client_id IS NULL)
    ),
    -- Reserved slugs belong to their presets.
    CONSTRAINT auth_provider_google_slug CHECK ((slug = 'google') = COALESCE(preset = 'google', false)),
    CONSTRAINT auth_provider_password_slug CHECK ((slug = 'password') = (kind = 'password'))
);

-- At most one password row and one Google preset row.
CREATE UNIQUE INDEX auth_provider_one_password_idx ON identity.auth_provider (kind) WHERE kind = 'password';
CREATE UNIQUE INDEX auth_provider_one_preset_idx ON identity.auth_provider (preset) WHERE preset IS NOT NULL;

-- The sealed client secret of a database-sourced provider: AES-256-GCM, the provider id and slug as
-- associated data, a fresh nonce per value. Never a column of the provider row, never returned.
CREATE TABLE identity.auth_provider_secret (
    provider_id uuid PRIMARY KEY REFERENCES identity.auth_provider (id) ON DELETE CASCADE,
    ciphertext bytea NOT NULL,
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 12),
    key_id text NOT NULL,
    updated_at timestamptz NOT NULL
);

-- A person's subject at an OIDC provider (Google keeps `identity."user".google_sub`). Personal data
-- class: staff, purpose authentication (ADR-0019); found, exported and erased with the person.
CREATE TABLE identity.user_identity (
    provider_id uuid NOT NULL REFERENCES identity.auth_provider (id),
    subject text NOT NULL CHECK (char_length(subject) BETWEEN 1 AND 255),
    user_id uuid NOT NULL REFERENCES identity."user" (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL,
    last_login_at timestamptz,
    PRIMARY KEY (provider_id, subject),
    UNIQUE (provider_id, user_id)
);

CREATE INDEX user_identity_user_idx ON identity.user_identity (user_id);

-- Which provider started a login, a session or a desktop sign-in, so a step-up returns to it.
ALTER TABLE identity.oidc_login ADD COLUMN provider_id uuid;
ALTER TABLE identity.session ADD COLUMN provider_id uuid;
ALTER TABLE identity.desktop_login ADD COLUMN provider_id uuid;

-- The old checks are replaced by strictly wider ones in the same release.
-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.session DROP CONSTRAINT session_sign_in_method_check;
ALTER TABLE identity.session
    ADD CONSTRAINT session_sign_in_method_check
    CHECK (sign_in_method IN ('google', 'dev', 'password', 'oidc')) NOT VALID;

-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.desktop_login DROP CONSTRAINT desktop_login_sign_in_method_check;
ALTER TABLE identity.desktop_login
    ADD CONSTRAINT desktop_login_sign_in_method_check
    CHECK (sign_in_method IN ('google', 'dev', 'password', 'oidc')) NOT VALID;
