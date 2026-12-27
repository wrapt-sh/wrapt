-- runner_join: OV4d2 (ADR-0125 section 4, plan 2026-12-05-ov4d2-laptop-servers D4). Expand only
-- (ADR-0003).
--
-- * threads.runner_pairing_token: the columns of a token issued for a Wrapt-dials join (Wrapt on
--   a computer without a stable address dials the new server and proves the token with the
--   `pair.v2-token` handshake). Wrapt must hold the token itself for that, so it is stored
--   **sealed** with `[threads] seat_key`:
--     join_sealed, join_nonce, join_key_id  the sealed token (AES-256-GCM); cleared by the
--                                           joiner's sweep once the token expired or its pairing
--                                           is confirmed or ended
--     join_address                          host[:port] Wrapt dials (read from the provider or
--                                           pasted by an administrator)
--     join_state                            waiting, unreachable, refused or joined
--     join_detail                           a short, non-secret reason for join_state
--     join_changed_at                       when join_state last changed
--   The partial index serves the joiner's read of rows that still hold a sealed token.
-- * threads.cloud_server: `firewall_port` (the one port the server's firewall opens, set for a
--   server created for a Wrapt-dials join) and `firewall_ref` (the provider's firewall id).
--
-- No person reference is added (the privacy handler is unchanged). No backfill. The previous
-- release (N-1) never writes the new columns, so its inserts leave them NULL.
-- The statements are idempotent, so the file can be run again.
--
-- Down path: N-1 ignores the new columns, so rolling back needs no data change. To remove them
-- after a rollback: DROP INDEX threads.runner_pairing_token_join; ALTER TABLE
-- threads.runner_pairing_token DROP COLUMN join_sealed, DROP COLUMN join_nonce, DROP COLUMN
-- join_key_id, DROP COLUMN join_address, DROP COLUMN join_state, DROP COLUMN join_detail, DROP
-- COLUMN join_changed_at; ALTER TABLE threads.cloud_server DROP COLUMN firewall_port, DROP
-- COLUMN firewall_ref.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.runner_pairing_token
    ADD COLUMN IF NOT EXISTS join_sealed bytea,
    ADD COLUMN IF NOT EXISTS join_nonce bytea,
    ADD COLUMN IF NOT EXISTS join_key_id text,
    ADD COLUMN IF NOT EXISTS join_address text,
    ADD COLUMN IF NOT EXISTS join_state text
        CHECK (join_state IN ('waiting', 'unreachable', 'refused', 'joined')),
    ADD COLUMN IF NOT EXISTS join_detail text,
    ADD COLUMN IF NOT EXISTS join_changed_at timestamptz;

-- join_sealed is added just above, so no row matches the predicate yet and the plain index builds
-- instantly.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX IF NOT EXISTS runner_pairing_token_join
    ON threads.runner_pairing_token (expires_at) WHERE join_sealed IS NOT NULL;

ALTER TABLE threads.cloud_server
    -- A TCP port, checked to 1-65535 below.
    -- squawk-ignore prefer-bigint-over-int
    ADD COLUMN IF NOT EXISTS firewall_port integer
        CHECK (firewall_port BETWEEN 1 AND 65535),
    ADD COLUMN IF NOT EXISTS firewall_ref text;
