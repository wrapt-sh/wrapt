-- tool_request: the replay ledger of `web.define_goal` (DT5b review M1, ADR-0012 R4). One row per
-- `(actor_key, idempotency_key)`, written in the same transaction as the goal change it describes
-- (or as an applied no-op), so a retry after a lost response returns the first result and never
-- overwrites an edit made in between. Same shape as `tasks.tool_request`; `actor_key` carries
-- only the agent reference and the accountable user's id. Rows older than a day are deleted by
-- the tracking-health run.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE web.tool_request (
    actor_key text NOT NULL,
    idempotency_key text NOT NULL,
    tool text NOT NULL,
    request_hash text NOT NULL,
    result jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (actor_key, idempotency_key)
);
CREATE INDEX tool_request_created_at ON web.tool_request (created_at);
