SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE tasks.apply_ledger (
    proposal_id uuid NOT NULL,
    operation text NOT NULL,
    fenced_through bigint NOT NULL DEFAULT 0,
    result jsonb,
    PRIMARY KEY (proposal_id, operation)
);

CREATE TABLE tasks.tool_request (
    actor_key text NOT NULL,
    idempotency_key text NOT NULL,
    tool text NOT NULL,
    request_hash text NOT NULL,
    result jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (actor_key, idempotency_key)
);
CREATE INDEX tool_request_created_at ON tasks.tool_request (created_at);
