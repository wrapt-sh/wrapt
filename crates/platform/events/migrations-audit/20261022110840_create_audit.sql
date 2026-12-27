-- create_audit: the append-only audit trail of ADR-0006 (entries, agent calls, dedupe).
-- Qualify every object with the crate's schema (audit.<name>); see ADR-0003.
-- No foreign keys: the trail outlives the rows it refers to. The schema is append-only
-- (`privileges = "append-only"` in migrators.toml), so the audit role cannot UPDATE or DELETE.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Monthly range partitions are created ahead by the partition maintenance job (partitions.rs).
CREATE TABLE audit.entry (
    id uuid NOT NULL,
    occurred_at timestamptz NOT NULL DEFAULT now(),
    category text NOT NULL CHECK (category IN ('security', 'domain_write', 'sensitive_read', 'agent_call')),
    action text NOT NULL,
    actor jsonb NOT NULL,
    actor_user_id uuid,
    agent_ref text,
    subject_ref text,
    subject_id uuid,
    outcome text NOT NULL CHECK (outcome IN ('success', 'denied', 'failed')),
    ip inet,
    user_agent text,
    request_id text,
    correlation_id uuid,
    event_id uuid,
    details jsonb NOT NULL DEFAULT '{}',
    PRIMARY KEY (id, occurred_at)
) PARTITION BY RANGE (occurred_at);

CREATE TABLE audit.entry_default PARTITION OF audit.entry DEFAULT;

CREATE TABLE audit.agent_call (
    id uuid NOT NULL,
    occurred_at timestamptz NOT NULL DEFAULT now(),
    category text NOT NULL CHECK (category IN ('security', 'domain_write', 'sensitive_read', 'agent_call')),
    action text NOT NULL,
    actor jsonb NOT NULL,
    actor_user_id uuid,
    agent_ref text,
    subject_ref text,
    subject_id uuid,
    outcome text NOT NULL CHECK (outcome IN ('success', 'denied', 'failed')),
    ip inet,
    user_agent text,
    request_id text,
    correlation_id uuid,
    event_id uuid,
    details jsonb NOT NULL DEFAULT '{}',
    PRIMARY KEY (id, occurred_at)
) PARTITION BY RANGE (occurred_at);

CREATE TABLE audit.agent_call_default PARTITION OF audit.agent_call DEFAULT;

CREATE TABLE audit.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);
