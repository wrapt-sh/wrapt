-- oauth_state: pending OAuth authorization requests (ADR-0015, SV3b plan 2026-10-27 D2).
-- One row per started consent: the SHA-256 of the state (never the state), who started it, the
-- reconnect target, and the PKCE verifier sealed like a credential. Consumed once by the callback,
-- deleted by disconnect, purged after expiry.
-- Qualify every object with the crate's schema (integrations.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE integrations.oauth_state (
    id uuid PRIMARY KEY,                                  -- UUIDv7; also part of the verifier's associated data
    state_hash bytea NOT NULL UNIQUE,                     -- SHA-256 of the state
    provider text NOT NULL,
    scope_kind text NOT NULL CHECK (scope_kind IN ('org', 'user')),
    -- Who started the flow. No foreign key: a module never references another module's table
    -- (ADR-0002); the callback compares it with the signed-in user.
    user_id uuid NOT NULL,
    connection_id uuid REFERENCES integrations.connection (id) ON DELETE CASCADE,  -- the reconnect target
    verifier_ciphertext bytea NOT NULL,                   -- the PKCE verifier under the DEK, tag appended
    verifier_nonce bytea NOT NULL,
    wrapped_dek bytea NOT NULL,
    kms_key_arn text NOT NULL,
    -- squawk-ignore prefer-bigint-over-int
    enc_version integer NOT NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL
);
CREATE INDEX oauth_state_expires_idx ON integrations.oauth_state (expires_at);
CREATE INDEX oauth_state_connection_idx ON integrations.oauth_state (connection_id);
CREATE INDEX oauth_state_user_idx ON integrations.oauth_state (user_id, provider);
