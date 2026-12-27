-- BD6 (ADR-0103): agent writes. `agent_edit` grows into the full edit record (as notes.agent_edit);
-- `apply_ledger` fences C8 apply handlers; `tool_request` makes write tools idempotent.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- `ops` holds the batch as the agent sent it (AgentBatch or AgentUpdate JSON). `before` holds the
-- JSON array of `ItemEdit` (the item as it was, the changed field groups and the after hashes).
-- `after_hashes` maps item id to the item's hash right after the batch. `inserted` lists the ids
-- the batch added. The new columns have defaults so rows written before BD6 stay valid.
ALTER TABLE boards.agent_edit
    ADD COLUMN source_ref text NOT NULL DEFAULT '',
    ADD COLUMN proposal_id uuid,
    ADD COLUMN idempotency_key text,
    ADD COLUMN after_hashes jsonb NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN inserted text[] NOT NULL DEFAULT '{}',
    ADD COLUMN doc_seq_before bigint NOT NULL DEFAULT 0,
    ADD COLUMN doc_seq_after bigint NOT NULL DEFAULT 0,
    ADD COLUMN summary jsonb NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN reverted_at timestamptz,
    ADD COLUMN reverted_by uuid;

-- The table has held no rows before BD6, so the plain index builds instantly.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX agent_edit_idempotency ON boards.agent_edit (board_id, source_ref, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX agent_edit_source ON boards.agent_edit (source_ref, created_at);

-- Apply handler ledger (module author guide section 5, obligation 1).
CREATE TABLE boards.apply_ledger (
    proposal_id uuid NOT NULL,
    operation text NOT NULL,
    fenced_through bigint NOT NULL DEFAULT 0,
    result jsonb,
    PRIMARY KEY (proposal_id, operation)
);

-- MCP request results commit atomically with the board write (as notes.tool_request).
CREATE TABLE boards.tool_request (
    actor_key text NOT NULL,
    idempotency_key text NOT NULL,
    tool text NOT NULL,
    request_hash text NOT NULL,
    result jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (actor_key, idempotency_key)
);

CREATE INDEX tool_request_created_at ON boards.tool_request (created_at);
