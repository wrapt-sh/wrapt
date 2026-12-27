-- action_receipt: the proof that an outbound action ran at the provider (ML1a, ADR-0015 outbound
-- layer, ADR-0110 §3 and §11 M5). One row per accepted action, written in the same transaction as
-- the `integrations.action.executed` event. It holds no address, subject or body: only ids.
-- `idempotency_key` is `<connection id>:<caller's key>`, so two connections never collide and a
-- key cannot be used to read another connection's receipt; a repeated key returns this row and
-- calls the provider no second time. `request_fingerprint` (SHA-256 of the message) tells a
-- retry from a different message under the same key.
-- Expand step only: a new table, nothing existing changes.
-- Qualify every object with the crate's schema (integrations.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE integrations.action_receipt (
    id uuid PRIMARY KEY,                                  -- UUIDv7
    -- Deleted with the connection (erasure of the person removes their receipts).
    connection_id uuid NOT NULL REFERENCES integrations.connection (id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('email')),
    provider text NOT NULL,
    idempotency_key text NOT NULL UNIQUE,
    request_fingerprint text NOT NULL,
    external_id text,                                     -- the provider's id (Gmail message id)
    thread_id text,                                       -- the provider's thread id
    status text NOT NULL CHECK (status IN ('executed')),
    created_at timestamptz NOT NULL
);
CREATE INDEX action_receipt_connection_id ON integrations.action_receipt (connection_id);
