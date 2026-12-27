-- create_request: service-level idempotency for page creation (AG7, D10). A caller that
-- supplies `idempotency_key` gets the original page back on a replay of the same request, and a
-- refusal when the key is reused for a different request. The row is written in the same
-- transaction as the page, so a replay after a failed caller still finds it.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE notes.create_request (
    actor_key text NOT NULL,
    idempotency_key text NOT NULL,
    note_id uuid NOT NULL,
    request_hash bytea NOT NULL,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (actor_key, idempotency_key)
);
