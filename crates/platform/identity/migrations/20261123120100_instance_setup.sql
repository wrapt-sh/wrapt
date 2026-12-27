-- instance_setup: the instance setup state and the one-time setup token (OS6c, ADR-0120 sections 1, 2
-- and 4). Expand only (ADR-0003): two new tables and one backfilled row; nothing existing changes.
-- Readers ship in the same release as the writer. Qualify every object with the crate's schema
-- (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The instance's setup state: at most one row (`id` is always true). `setup_completed_at` is NULL while
-- setup is pending. A missing row reads as completed (fail safe). `preset` is the preset the first admin
-- chose in the wizard. `setup_completed_by` follows the user row's own erasure (ON DELETE SET NULL).
-- Personal data class: staff, purpose showing who completed setup (ADR-0019).
CREATE TABLE identity.instance (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    setup_completed_at timestamptz,
    setup_completed_by uuid REFERENCES identity."user" (id) ON DELETE SET NULL,
    preset text CHECK (preset IN ('personal', 'company')),
    created_at timestamptz NOT NULL
);

-- Setup tokens: only the SHA-256 of the token is stored. An exchange opens a setup session whose
-- SHA-256 and expiry live on the same row (never later than the token's own expiry). The row is burned
-- (`used_at`) when the first admin is created. Credentials only: class secrets (ADR-0019).
CREATE TABLE identity.setup_token (
    id uuid PRIMARY KEY,
    token_hash bytea NOT NULL UNIQUE,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    session_hash bytea,
    session_expires_at timestamptz,
    CONSTRAINT setup_token_session_shape CHECK ((session_hash IS NULL) = (session_expires_at IS NULL))
);

CREATE UNIQUE INDEX setup_token_session_idx ON identity.setup_token (session_hash) WHERE session_hash IS NOT NULL;

-- backfill: an instance that already has an active, non-system admin is complete; a fresh one is pending.
INSERT INTO identity.instance (id, setup_completed_at, created_at)
SELECT true,
       CASE WHEN EXISTS (
           SELECT 1 FROM identity."user" WHERE role = 'admin' AND status = 'active' AND NOT is_system
       ) THEN now() END,
       now()
ON CONFLICT (id) DO NOTHING;
