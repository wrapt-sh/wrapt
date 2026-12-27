-- issued_token: every short-lived provider token issued to a holder (a GitHub installation token
-- minted for a thread), so it can be revoked at the provider before it expires (ADR-0057 control 6,
-- plan 2026-12-01-threads-token-revocation). The provider revokes an installation token only when
-- called with that token, so the token is kept sealed (the credential store's envelope: fresh DEK,
-- associated data `issued_token` and the row id) while it can still be revoked: the sealed columns
-- are present exactly when the state is `live` or `revoking` and cleared when the row is final.
-- No column holds the token in clear. `holder` is the thread key (`TH-n`, no foreign key: a module
-- never references another module's table, ADR-0002). `restricted` records that the token was
-- minted with public writes blocked. Final rows are deleted by the privacy sweeper (12 months
-- after expiry).
-- Expand step only: a new table, nothing existing changes.
-- Qualify every object with the crate's schema (integrations.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE integrations.issued_token (
    id uuid PRIMARY KEY,                                  -- UUIDv7; also part of the sealed token's associated data
    provider text NOT NULL,
    -- Deleted with the connection: the connection's credentials are gone, nothing could revoke.
    connection_id uuid NOT NULL REFERENCES integrations.connection (id) ON DELETE CASCADE,
    holder text NOT NULL,                                 -- the thread key
    account text NOT NULL,                                -- the installation id
    resources text[] NOT NULL,                            -- the repositories the token covers
    permissions jsonb NOT NULL,
    restricted boolean NOT NULL,                          -- minted with public writes blocked
    issued_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    state text NOT NULL CHECK (state IN ('live', 'revoking', 'revoked', 'expired')),
    revoke_reason text CHECK (revoke_reason IN ('class_gained', 'thread_ended', 'repository_public')),
    revoke_requested_at timestamptz,
    revoked_at timestamptz,
    -- squawk-ignore prefer-bigint-over-int
    attempts integer NOT NULL DEFAULT 0,
    next_attempt_at timestamptz,
    last_error text,                                      -- a stable error code, never a secret
    ciphertext bytea,                                     -- the token under the DEK, tag appended
    nonce bytea,
    wrapped_dek bytea,
    key_ref text,
    -- squawk-ignore prefer-bigint-over-int
    enc_version integer,
    CONSTRAINT issued_token_sealed_while_revocable CHECK (
        (state IN ('live', 'revoking')
            AND ciphertext IS NOT NULL AND nonce IS NOT NULL AND wrapped_dek IS NOT NULL
            AND key_ref IS NOT NULL AND enc_version IS NOT NULL)
        OR (state IN ('revoked', 'expired')
            AND ciphertext IS NULL AND nonce IS NULL AND wrapped_dek IS NULL
            AND key_ref IS NULL AND enc_version IS NULL)
    )
);
CREATE INDEX issued_token_holder_idx ON integrations.issued_token (holder)
    WHERE state IN ('live', 'revoking');
CREATE INDEX issued_token_next_attempt_idx ON integrations.issued_token (next_attempt_at)
    WHERE state = 'revoking';
CREATE INDEX issued_token_expires_idx ON integrations.issued_token (expires_at);
CREATE INDEX issued_token_restricted_live_idx ON integrations.issued_token (connection_id)
    WHERE restricted AND state = 'live';
