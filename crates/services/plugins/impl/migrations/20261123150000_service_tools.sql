-- service_tools: the tools a service plugin serves over MCP, as the last refresh found them (PL8
-- D6), and the ledger of the core review handler that forwards an approved write tool call (PL8
-- A2). Expand only, own schema only.
-- Qualify every object with the crate's schema (plugins.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Only tools the admin approved (`permissions.mcp_tools`) are stored. Access, scopes and data
-- classes are NOT stored: they are read from the approved manifest on every use, so what the
-- plugin claims is never what classifies a tool. `remote_name` is the name the plugin itself
-- uses in `tools/list` and `tools/call`; `name` is the normalized `<plugin id>.<tool>`.
CREATE TABLE plugins.service_tool (
    plugin_id text NOT NULL REFERENCES plugins.plugin (id),
    name text NOT NULL,
    remote_name text NOT NULL,
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 200),
    description text NOT NULL CHECK (char_length(description) <= 1000),
    input_schema jsonb NOT NULL CHECK (octet_length(input_schema::text) <= 32768),
    refreshed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (plugin_id, name)
);

-- One row per (proposal, operation) of `plugins.service_tool_call` (module author guide section
-- 5, obligation 1): the fence, the claim made before the plugin is called, and the recorded
-- result. `status`: `open` (fence only), `claimed` (the call may be on its way), `done`,
-- `failed` (a certain failure: nothing was done) or `unknown` (the call was sent and its outcome
-- cannot be told). `plugin_id` is set when the call is claimed and lets a purge delete the row.
CREATE TABLE plugins.service_call_ledger (
    proposal_id uuid NOT NULL,
    operation text NOT NULL CHECK (operation IN ('apply', 'revert')),
    plugin_id text,
    fenced_through bigint NOT NULL DEFAULT 0,
    status text NOT NULL DEFAULT 'open'
        CHECK (status IN ('open', 'claimed', 'done', 'failed', 'unknown')),
    claimed_at timestamptz,
    result jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (proposal_id, operation)
);
CREATE INDEX service_call_ledger_plugin_idx
    ON plugins.service_call_ledger (plugin_id) WHERE plugin_id IS NOT NULL;
