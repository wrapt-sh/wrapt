-- Atomic replay results shared by Comments and later Inbox MCP write tools (MCP2 R4).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE shell.tool_request (
    actor_key text NOT NULL,
    idempotency_key text NOT NULL,
    tool text NOT NULL,
    request_hash text NOT NULL,
    result jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (actor_key, idempotency_key)
);

CREATE INDEX tool_request_created_at ON shell.tool_request (created_at);
