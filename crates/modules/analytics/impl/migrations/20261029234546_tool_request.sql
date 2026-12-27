-- tool_request: the replay ledger of `product.create_annotation` (DT6b review finding 4,
-- ADR-0012 R4). One row per `(actor_key, idempotency_key)`, written in the same transaction as
-- the annotation it describes, so a retry after a lost response returns the first annotation and
-- writes no second row and no second event. `actor_key` carries only the agent reference and the
-- accountable user's id. Same shape as `web.tool_request`.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.tool_request (
    actor_key text NOT NULL,
    idempotency_key text NOT NULL,
    tool text NOT NULL,
    request_hash text NOT NULL,
    result jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (actor_key, idempotency_key)
);
CREATE INDEX tool_request_created_at ON analytics.tool_request (created_at);
