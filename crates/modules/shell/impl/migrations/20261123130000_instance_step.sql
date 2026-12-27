-- Instance setup steps (OS6c, ADR-0120 section 2): the state an administrator gave a setup step
-- (`done` or `dismissed`); no row means `todo`. It stores no actor: the audit event carries who.
-- This migration reads no other schema (ADR-0002); expand-only (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE shell.instance_step (
    step_id text PRIMARY KEY,
    state text NOT NULL,
    updated_at timestamptz NOT NULL,
    CONSTRAINT instance_step_state_check CHECK (state IN ('done', 'dismissed')),
    CONSTRAINT instance_step_step_check CHECK (length(step_id) BETWEEN 1 AND 64)
);
