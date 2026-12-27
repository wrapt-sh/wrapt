-- password_credentials: password sign-in storage (OS6a, ADR-0120 section 3, ADR-0009).
-- Expand only (ADR-0003): three new tables, and the `sign_in_method` check of `session` and
-- `desktop_login` is replaced by a strictly wider one that also accepts 'password'. The new checks are
-- NOT VALID and validated by the next migration. Readers of 'password' ship in the same release as
-- the writer, which stays off until `[identity.password] enabled` is set (default false).
-- Qualify every object with the crate's schema (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- One credential per person and kind. `hash` is a PHC string (argon2id, parameters inside). `version`
-- is bumped by a change or a reset so a sign-in that verified an older hash cannot start a session.
-- Personal data class: secrets (ADR-0019); erased with the person.
CREATE TABLE identity.credential (
    user_id uuid NOT NULL REFERENCES identity."user" (id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('password', 'passkey')),
    hash text NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    last_used_at timestamptz,
    PRIMARY KEY (user_id, kind)
);

-- Failed-attempt counters keyed by a SHA-256 of "acct:<lowercase email>" or "ip:<address>", never by
-- the clear value. `locked_until` is never permanent (capped at 15 minutes by the service).
CREATE TABLE identity.auth_throttle (
    key_hash bytea PRIMARY KEY,
    failures bigint NOT NULL DEFAULT 0 CHECK (failures >= 0),
    locked_until timestamptz,
    updated_at timestamptz NOT NULL
);

CREATE INDEX auth_throttle_updated_idx ON identity.auth_throttle (updated_at);

-- Reset tokens: only the SHA-256 of the token is stored. `mail` tokens last an hour, `admin` links a day.
CREATE TABLE identity.password_reset (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES identity."user" (id) ON DELETE CASCADE,
    token_hash bytea NOT NULL UNIQUE,
    kind text NOT NULL CHECK (kind IN ('mail', 'admin')),
    created_by uuid REFERENCES identity."user" (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at timestamptz
);

CREATE INDEX password_reset_user_idx ON identity.password_reset (user_id);

-- The old checks are replaced by strictly wider ones in the same release, so no existing client loses a
-- guarantee it relied on.
-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.session DROP CONSTRAINT session_sign_in_method_check;
ALTER TABLE identity.session
    ADD CONSTRAINT session_sign_in_method_check
    CHECK (sign_in_method IN ('google', 'dev', 'password')) NOT VALID;

-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.desktop_login DROP CONSTRAINT desktop_login_sign_in_method_check;
ALTER TABLE identity.desktop_login
    ADD CONSTRAINT desktop_login_sign_in_method_check
    CHECK (sign_in_method IN ('google', 'dev', 'password')) NOT VALID;
