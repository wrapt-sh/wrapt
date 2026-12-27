-- runner_link: OV4c (ADR-0125 section 4, plan 2026-12-03-ov4c-runner-link D4, D7, D10). Expand
-- only (ADR-0003).
--
-- * threads.runner_link_key: Wrapt's own Ed25519 link key, one row for the instance
--   (`id = 1`). The private key is sealed with AES-256-GCM under `[threads] seat_key`;
--   `public_key` is the OpenSSH line paired machines pin and `fingerprint` its SHA-256 form. The
--   row is created by INSERT ... ON CONFLICT DO NOTHING and never replaced, because paired
--   machines pin the key.
-- * threads.runner_pairing: nullable link columns. A pairing with `link_direction` NULL is an
--   OV4b pairing in direct mode and behaves exactly as before.
--     link_direction        who dials: wrapt_dials or runner_dials
--     link_address          wrapt_dials: the host[:port] the administrator typed
--     wrapt_key_fingerprint the fingerprint of Wrapt's link key given to the machine
--     link_versions         the link versions the machine reported at pairing
--     link_state            the last known state of the link (shown to administrators)
--     link_changed_at       when link_state last changed
--     end_told_at           when an ended pairing's machine was told (the dialer stops then)
--     link_detail           a short, non-secret reason for link_state
--
-- No backfill. The statements are idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) ignores the new table and columns, so rolling back needs
-- no data change. To remove them after a rollback: DROP TABLE threads.runner_link_key; DROP
-- INDEX threads.runner_pairing_link; ALTER TABLE threads.runner_pairing DROP COLUMN
-- link_direction, DROP COLUMN link_address, DROP COLUMN wrapt_key_fingerprint, DROP COLUMN
-- link_versions, DROP COLUMN link_state, DROP COLUMN link_changed_at, DROP COLUMN end_told_at,
-- DROP COLUMN link_detail.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS threads.runner_link_key (
    -- One row for the instance: the id is always 1.
    -- squawk-ignore prefer-bigint-over-smallint
    id smallint PRIMARY KEY CHECK (id = 1),
    public_key text NOT NULL,
    fingerprint text NOT NULL,
    sealed bytea NOT NULL,
    nonce bytea NOT NULL,
    key_id text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE threads.runner_pairing
    ADD COLUMN IF NOT EXISTS link_direction text
        CHECK (link_direction IN ('wrapt_dials', 'runner_dials')),
    ADD COLUMN IF NOT EXISTS link_address text,
    ADD COLUMN IF NOT EXISTS wrapt_key_fingerprint text,
    -- Link protocol versions are small numbers (1 today).
    -- squawk-ignore prefer-bigint-over-smallint
    ADD COLUMN IF NOT EXISTS link_versions smallint[],
    ADD COLUMN IF NOT EXISTS link_state text
        CHECK (link_state IN ('connected', 'waiting', 'version_refused', 'key_refused',
                              'unreachable', 'unknown_to_machine')),
    ADD COLUMN IF NOT EXISTS link_changed_at timestamptz,
    ADD COLUMN IF NOT EXISTS end_told_at timestamptz,
    ADD COLUMN IF NOT EXISTS link_detail text;

-- The table holds one row per pairing (a handful), so the short lock of a plain build is fine.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX IF NOT EXISTS runner_pairing_link
    ON threads.runner_pairing (link_direction, state);
