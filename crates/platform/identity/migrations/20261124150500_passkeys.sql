-- passkeys: WebAuthn sign-in and step-up storage (OS6h, ADR-0120 section 3, ADR-0009).
-- Expand only (ADR-0003): two new tables; the `sign_in_method` check of `session` and
-- `desktop_login` and the `kind` check of `auth_provider` are replaced by strictly wider ones that
-- also accept 'passkey'; the new checks are NOT VALID and validated by the next migration. Readers of
-- 'passkey' ship in the same release as the writers, which stay off until `[identity.passkey] enabled`
-- is set (default false) and an admin enables the method; no `passkey` provider row exists until then
-- and disabling deletes it, so an older release never meets the unknown kind.
-- The sets also keep 'magic_link' (OS6i, migration 20261124140000), which runs first.
-- Qualify every object with the crate's schema (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- One row per passkey of a person. `credential` is the serialized public credential of webauthn-rs
-- (public key, counter, backup flags): never returned by any API, never logged. `credential_id` is
-- unique across people, so a credential cannot belong to two accounts. Personal data class: staff,
-- purpose authentication (ADR-0019); erased with the person.
CREATE TABLE identity.passkey (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES identity."user" (id) ON DELETE CASCADE,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 60),
    credential_id bytea NOT NULL UNIQUE CHECK (octet_length(credential_id) BETWEEN 1 AND 1023),
    credential jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    last_used_at timestamptz
);

CREATE INDEX passkey_user_idx ON identity.passkey (user_id);

-- Ceremony state, single use and short lived (5 minutes): `finish` deletes the row first. `user_id` is
-- the signed-in person for a registration or a step-up and NULL for the anonymous sign-in.
-- `client_hash` is the SHA-256 of the client address (never the address), for the per-address cap of
-- live challenges. `state` is the serialized webauthn-rs ceremony state and holds a challenge: never
-- logged.
CREATE TABLE identity.passkey_challenge (
    id uuid PRIMARY KEY,
    purpose text NOT NULL CHECK (purpose IN ('register', 'authenticate', 'step_up')),
    user_id uuid REFERENCES identity."user" (id) ON DELETE CASCADE,
    client_hash bytea,
    state jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    CONSTRAINT passkey_challenge_expiry_check CHECK (expires_at > created_at),
    CONSTRAINT passkey_challenge_owner_check CHECK ((purpose = 'authenticate') = (user_id IS NULL))
);

CREATE INDEX passkey_challenge_user_idx ON identity.passkey_challenge (user_id) WHERE user_id IS NOT NULL;
CREATE INDEX passkey_challenge_client_idx ON identity.passkey_challenge (client_hash) WHERE client_hash IS NOT NULL;
CREATE INDEX passkey_challenge_expires_idx ON identity.passkey_challenge (expires_at);

-- The old checks are replaced by strictly wider ones in the same release, so no existing client loses
-- a guarantee it relied on.
-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.session DROP CONSTRAINT session_sign_in_method_check;
ALTER TABLE identity.session
    ADD CONSTRAINT session_sign_in_method_check
    CHECK (sign_in_method IN ('google', 'dev', 'password', 'oidc', 'magic_link', 'passkey')) NOT VALID;

-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.desktop_login DROP CONSTRAINT desktop_login_sign_in_method_check;
ALTER TABLE identity.desktop_login
    ADD CONSTRAINT desktop_login_sign_in_method_check
    CHECK (sign_in_method IN ('google', 'dev', 'password', 'oidc', 'magic_link', 'passkey')) NOT VALID;

-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.auth_provider DROP CONSTRAINT auth_provider_kind_check;
ALTER TABLE identity.auth_provider
    ADD CONSTRAINT auth_provider_kind_check
    CHECK (kind IN ('password', 'oidc', 'magic_link', 'passkey')) NOT VALID;

-- A passkey provider has no issuer, client or preset and the slug `passkey`. The slug is not reserved
-- the other way round: an OIDC provider may already hold it (valid before this release), and enabling
-- the method then answers `passkey_slug_taken`.
ALTER TABLE identity.auth_provider
    ADD CONSTRAINT auth_provider_passkey_shape
    CHECK (kind <> 'passkey' OR (issuer_url IS NULL AND client_id IS NULL AND preset IS NULL)) NOT VALID;
ALTER TABLE identity.auth_provider
    ADD CONSTRAINT auth_provider_passkey_slug
    CHECK (kind <> 'passkey' OR slug = 'passkey') NOT VALID;

-- At most one passkey row. The table is a handful of rows and no row is of this kind yet, so the index
-- is built over nothing; a concurrent build would need a separate migration outside a transaction, for
-- no gain.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX auth_provider_one_passkey_idx ON identity.auth_provider (kind) WHERE kind = 'passkey';
