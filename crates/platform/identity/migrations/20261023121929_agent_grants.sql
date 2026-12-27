-- agent_grants: the agent epoch, agent grants and their tokens (ADR-0009 agent grants, plan D4 of ADR-0012).
-- Qualify every object with the crate's schema (identity.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- One row: the global agent epoch and the freeze flag. A grant works only while its epoch equals the
-- current one and the flag is off.
CREATE TABLE identity.agent_epoch (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    epoch bigint NOT NULL CHECK (epoch >= 1),
    frozen boolean NOT NULL,
    changed_at timestamptz NOT NULL,
    changed_by uuid REFERENCES identity."user" (id),
    reason text NOT NULL
);

INSERT INTO identity.agent_epoch (id, epoch, frozen, changed_at, changed_by, reason)
VALUES (true, 1, false, now(), NULL, 'initial');

CREATE TABLE identity.agent_grant (
    id uuid PRIMARY KEY,
    on_behalf_of uuid NOT NULL REFERENCES identity."user" (id),
    subject_ref text NOT NULL,
    scopes text[] NOT NULL,
    data_classes text[] NOT NULL DEFAULT '{}',
    -- null, or [{"ref": "TH-12", "module": "threads", "id": "<uuid>"}]
    resource_limit jsonb,
    toolsets text[] NOT NULL DEFAULT '{}',
    policies jsonb NOT NULL DEFAULT '{}',
    audience text[] NOT NULL DEFAULT '{api,mcp}',
    binding text NOT NULL CHECK (binding IN ('sandbox', 'probe')),
    sandbox_id text,
    epoch bigint NOT NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    revoked_reason text,
    created_by jsonb NOT NULL,
    CHECK ((binding = 'sandbox') = (sandbox_id IS NOT NULL)),
    CHECK (expires_at > created_at)
);

CREATE INDEX agent_grant_user_idx ON identity.agent_grant (on_behalf_of) WHERE revoked_at IS NULL;

-- One live grant per sandbox: the broker pulls the grant by sandbox id.
CREATE UNIQUE INDEX agent_grant_sandbox_live_idx ON identity.agent_grant (sandbox_id) WHERE revoked_at IS NULL;

CREATE TABLE identity.agent_token (
    id uuid PRIMARY KEY,
    grant_id uuid NOT NULL REFERENCES identity.agent_grant (id),
    token_hash bytea NOT NULL UNIQUE,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz
);

CREATE INDEX agent_token_grant_idx ON identity.agent_token (grant_id);
