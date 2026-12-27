-- runner_pairing: OV4b (ADR-0125 section 3, plan 2026-12-02-ov4b-pairing D12). Expand only
-- (ADR-0003).
--
-- * threads.runner_pairing: one row per pairing of a machine as a runner. A pairing starts
--   `pending` (the machine is known, nothing was delivered to it), becomes `confirmed` when an
--   admin confirms the key fingerprint with a fresh sign-in, and ends `cancelled` or `replaced`.
--   `account_id` / `account_name` name the control-plane service account made for it; the
--   unique index keeps at most one pending pairing per profile name.
-- * threads.runner_pairing_token: the one-time token an admin creates for "a server you create
--   yourself" (the machine dials Wrapt with it). Only its SHA-256 hash is stored. `pairing_id`
--   and `key_fingerprint` are recorded when the token is used, so a claim repeated with the same
--   key returns the same pairing and creates nothing (review M6).
--
-- `created_by`, `confirmed_by` and `ended_by` are person references registered in the threads
-- privacy handler (ADR-0019).
--
-- The statements are idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) ignores both tables, so rolling back needs no data
-- change. To remove them after a rollback: DROP TABLE threads.runner_pairing_token,
-- threads.runner_pairing.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS threads.runner_pairing (
    id uuid PRIMARY KEY,
    profile text NOT NULL,
    adopting boolean NOT NULL DEFAULT false,
    method text NOT NULL CHECK (method IN ('code', 'token')),
    state text NOT NULL CHECK (state IN ('pending', 'confirmed', 'cancelled', 'replaced')),
    public_key text NOT NULL,
    fingerprint text NOT NULL,
    hostname text NOT NULL,
    address text,
    kind text NOT NULL,
    backend_identity text NOT NULL,
    -- The machine-local Docker endpoint it reported (adoption writes it into config.host).
    docker_host text,
    account_id uuid NOT NULL UNIQUE,
    account_name text NOT NULL,
    created_at timestamptz NOT NULL,
    created_by uuid,
    confirmed_at timestamptz,
    confirmed_by uuid,
    ended_at timestamptz,
    ended_by uuid
);

CREATE UNIQUE INDEX IF NOT EXISTS runner_pairing_one_pending
    ON threads.runner_pairing (profile) WHERE state = 'pending';

CREATE TABLE IF NOT EXISTS threads.runner_pairing_token (
    id uuid PRIMARY KEY,
    token_hash bytea NOT NULL UNIQUE,
    profile text,
    adopt boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    pairing_id uuid,
    key_fingerprint text
);
