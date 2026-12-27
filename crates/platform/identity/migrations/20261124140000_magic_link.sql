-- magic_link: email sign-in links (OS6i, ADR-0120 section 3, ADR-0009).
-- Expand only (ADR-0003): one new table; the `kind` and `slug` checks of `auth_provider` and the
-- `sign_in_method` checks of `session` and `desktop_login` are replaced by strictly wider ones (NOT
-- VALID, validated by the next migration); two new checks on `auth_provider` are NOT VALID too. The
-- registry row (kind and slug `magic_link`) is created only when an administrator enables the
-- method, so a previous binary never meets a kind it cannot decode before then. Readers of
-- 'magic_link' ship in the same release as the writer. Qualify every object with the crate's
-- schema (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- A link: only the SHA-256 of the token and of the browser-binding cookie value are stored, never
-- the clear values and never an address. Personal data class: secrets (ADR-0019); erased with the
-- person and pruned a day after use or expiry.
CREATE TABLE identity.magic_link (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES identity."user" (id) ON DELETE CASCADE,
    token_hash bytea NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    browser_hash bytea NOT NULL CHECK (octet_length(browser_hash) = 32),
    return_path text CHECK (return_path IS NULL OR char_length(return_path) <= 2048),
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at timestamptz
);

CREATE INDEX magic_link_user_idx ON identity.magic_link (user_id);

-- The registry gains the kind and its one managed slug. The slug check admits exactly one more value;
-- `magic_link` has an underscore, which no admin-created provider slug may contain, so it cannot
-- collide with one. `slug` is unique, so the shape check below also bounds the kind to one row.
-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.auth_provider DROP CONSTRAINT auth_provider_kind_check;
ALTER TABLE identity.auth_provider
    ADD CONSTRAINT auth_provider_kind_check
    CHECK (kind IN ('password', 'oidc', 'magic_link')) NOT VALID;

-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.auth_provider DROP CONSTRAINT auth_provider_slug_check;
ALTER TABLE identity.auth_provider
    ADD CONSTRAINT auth_provider_slug_check
    CHECK (slug ~ '^[a-z0-9]([a-z0-9-]{0,38}[a-z0-9])?$' OR slug = 'magic_link') NOT VALID;

-- A magic-link row has no issuer, client or preset, and the slug `magic_link` belongs to the kind.
ALTER TABLE identity.auth_provider
    ADD CONSTRAINT auth_provider_magic_link_shape
    CHECK (kind <> 'magic_link' OR (issuer_url IS NULL AND client_id IS NULL AND preset IS NULL)) NOT VALID;
ALTER TABLE identity.auth_provider
    ADD CONSTRAINT auth_provider_magic_link_slug
    CHECK ((slug = 'magic_link') = (kind = 'magic_link')) NOT VALID;

-- The old checks are replaced by strictly wider ones in the same release.
-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.session DROP CONSTRAINT session_sign_in_method_check;
ALTER TABLE identity.session
    ADD CONSTRAINT session_sign_in_method_check
    CHECK (sign_in_method IN ('google', 'dev', 'password', 'oidc', 'magic_link')) NOT VALID;

-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.desktop_login DROP CONSTRAINT desktop_login_sign_in_method_check;
ALTER TABLE identity.desktop_login
    ADD CONSTRAINT desktop_login_sign_in_method_check
    CHECK (sign_in_method IN ('google', 'dev', 'password', 'oidc', 'magic_link')) NOT VALID;
