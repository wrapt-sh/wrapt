-- create_idempotency: the idempotency-key store of ADR-0004 (plan D10).
-- One row per (credential, key): the claim, then the stored outcome for 24 hours.
-- Qualify every object with the crate's schema (api.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE api.idempotency (
    -- Authenticated.credential_id: the session, token or agent grant (ADR-0004's column name).
    principal_id uuid NOT NULL,
    key text NOT NULL CHECK (char_length(key) BETWEEN 1 AND 64),
    method text NOT NULL,
    path text NOT NULL,
    request_hash bytea NOT NULL,
    state text NOT NULL CHECK (state IN ('in_progress', 'completed')),
    -- Changes whenever the claim is taken over, so a late original cannot complete a newer attempt.
    attempt uuid NOT NULL,
    access_fingerprint text NOT NULL,
    -- bigint, not smallint: squawk's prefer-bigint-over-smallint rule; the check keeps it an HTTP status.
    status bigint CHECK (status BETWEEN 100 AND 599),
    -- {"headers": {...}, "body": <json> | null, "omitted": bool}
    response jsonb,
    -- Entities whose content the stored response carries; every one is re-authorized on replay.
    resource_ids uuid[] NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (principal_id, key)
);

CREATE INDEX idempotency_expires_at_idx ON api.idempotency (expires_at);
