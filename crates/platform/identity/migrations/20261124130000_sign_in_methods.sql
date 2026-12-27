-- sign_in_methods: a person's linked sign-in methods (OS6g-2, ADR-0120 sections 3 and 5).
-- Expand only (ADR-0003): `user_identity.id` (nullable, defaulted for new rows, backfilled once),
-- `user.google_linked_at` (nullable) and the new table `link_login`. The previous binary names no
-- `id` column when it writes `user_identity`, so the default fills it; it never reads
-- `link_login`, so a link intent is unknown to its callback (which answers its invalid-request
-- page). Qualify every object with the crate's schema (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- A stable id for a linked identity, so the web can address it without exposing the subject.
-- Added without a default (no table rewrite), then defaulted for later rows and backfilled with
-- distinct values; the unique index follows in the next migration, built concurrently.
ALTER TABLE identity.user_identity ADD COLUMN id uuid;
ALTER TABLE identity.user_identity ALTER COLUMN id SET DEFAULT gen_random_uuid();
UPDATE identity.user_identity SET id = gen_random_uuid() WHERE id IS NULL;

-- When the Google subject was last linked. NULL means the account was created by that sign-in
-- (the list then shows `created_at`). Personal data class unchanged: staff, authentication.
ALTER TABLE identity."user" ADD COLUMN google_linked_at timestamptz;

-- A one-time intent to link a provider identity to a signed-in person: created by an API call that
-- needed a fresh sign-in, bound to the authorizing session, consumed by the shared callback.
-- Deliberately not `oidc_login`: the previous binary's callback reads only that table, so it can
-- never turn a link into a sign-in. `provider_id` NULL is Google (as `oidc_login` records it).
-- Holds no secret in the clear that a person could read back: the state and the binding are
-- stored as SHA-256 hashes; the nonce and PKCE verifier are single-use and 10 minutes old at most.
-- Personal data class: staff, purpose authentication (ADR-0019).
CREATE TABLE identity.link_login (
    state_hash bytea PRIMARY KEY CHECK (octet_length(state_hash) = 32),
    binding_hash bytea NOT NULL CHECK (octet_length(binding_hash) = 32),
    nonce text NOT NULL,
    pkce_verifier text NOT NULL,
    session_id uuid NOT NULL REFERENCES identity.session (id) ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES identity."user" (id) ON DELETE CASCADE,
    provider_id uuid REFERENCES identity.auth_provider (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL
);

CREATE INDEX link_login_user_idx ON identity.link_login (user_id);
CREATE INDEX link_login_expires_idx ON identity.link_login (expires_at);
