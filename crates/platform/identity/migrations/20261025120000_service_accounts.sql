-- service_accounts: minimal service accounts (AG3 plan D7, ADR-0009 "PATs, CLI login and service accounts").
-- Qualify every object with the crate's schema (identity.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- A service account is a named, non-human credential holder. It acts as the system user (the
-- accountable user of every integration) and holds exactly its `scopes` and no data class.
CREATE TABLE identity.service_account (
    id uuid PRIMARY KEY,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    scopes text[] NOT NULL CHECK (cardinality(scopes) >= 1),
    created_at timestamptz NOT NULL,
    created_by jsonb NOT NULL,
    revoked_at timestamptz
);

-- A name is unique among live accounts; a revoked name can be used again.
CREATE UNIQUE INDEX service_account_name_live_idx ON identity.service_account (name) WHERE revoked_at IS NULL;

-- Only the SHA-256 of a token is stored. A token lives at most one year.
CREATE TABLE identity.service_account_token (
    id uuid PRIMARY KEY,
    account_id uuid NOT NULL REFERENCES identity.service_account (id),
    token_hash bytea NOT NULL UNIQUE,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    CHECK (expires_at > created_at AND expires_at <= created_at + interval '1 year')
);

CREATE INDEX service_account_token_account_idx ON identity.service_account_token (account_id);

-- The sweep deletes tokens that expired long ago.
CREATE INDEX service_account_token_expires_idx ON identity.service_account_token (expires_at);
