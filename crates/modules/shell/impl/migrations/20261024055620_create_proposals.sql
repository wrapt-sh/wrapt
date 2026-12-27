-- create_proposals: proposals, transition history and policy run budgets (ADR-0090, SV8b D2).
-- Qualify every object with the crate's schema (shell.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE shell.proposal (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    kind text NOT NULL,
    class text NOT NULL,
    target_ref text NULL,
    target_id uuid NULL,
    target_module text NOT NULL,
    base_version bigint NULL,
    payload jsonb NOT NULL,
    rationale_md text NULL,
    sources jsonb NOT NULL DEFAULT '[]',
    confidence real NULL,
    source_ref text NOT NULL,
    source_id uuid NULL,
    proposer jsonb NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    submitted jsonb NOT NULL,
    idempotency_key text NOT NULL,
    state text NOT NULL,
    decided_by text NULL,
    decision jsonb NULL,
    guards jsonb NULL,
    policy_outcome jsonb NULL,
    test boolean NOT NULL DEFAULT false,
    reviewers uuid[] NOT NULL,
    applied jsonb NULL,
    error jsonb NULL,
    stale_at timestamptz NULL,
    expires_at timestamptz NOT NULL,
    visibility text NOT NULL,
    acl_principals uuid[] NOT NULL,
    data_class text NULL,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    fields text[] NOT NULL DEFAULT '{}',
    field_classes text[] NOT NULL DEFAULT '{}',
    edits jsonb NULL,
    validated jsonb NULL,
    op text NULL,
    op_actor jsonb NULL,
    attempt bigint NOT NULL DEFAULT 0,
    op_attempts bigint NOT NULL DEFAULT 0,
    last_attempt_at timestamptz NULL,
    CONSTRAINT proposal_idempotency_key UNIQUE (created_by, source_ref, idempotency_key),
    CONSTRAINT proposal_state_check CHECK (
        state IN ('pending', 'approved', 'applied', 'failed', 'rejected', 'expired', 'withdrawn', 'auto_applied', 'reverted')
    ),
    CONSTRAINT proposal_class_check CHECK (
        class IN ('entity_patch', 'entity_create', 'long_text', 'outbound_action')
    ),
    -- A creation binds to its new target when the application result is recorded. Other
    -- classes always have a target. No graph FK: lifecycle handling belongs to the service.
    CONSTRAINT proposal_target_check CHECK (
        (class = 'entity_create' AND (
            (state IN ('applied', 'auto_applied', 'reverted') AND target_id IS NOT NULL)
            OR (state NOT IN ('applied', 'auto_applied', 'reverted') AND target_id IS NULL)
        )) OR (class <> 'entity_create' AND target_id IS NOT NULL)
    ),
    CONSTRAINT proposal_decided_by_check CHECK (decided_by IN ('user', 'policy')),
    CONSTRAINT proposal_op_check CHECK (op IN ('apply', 'retry', 'revert')),
    -- IS NOT DISTINCT FROM avoids admitting a pending apply with NULL decided_by through
    -- SQL's three-valued CHECK semantics.
    CONSTRAINT proposal_op_state_check CHECK (
        op IS NULL
        OR (op = 'apply' AND (
            state = 'approved' OR (state = 'pending' AND decided_by IS NOT DISTINCT FROM 'policy')
        ))
        OR (op = 'retry' AND state = 'failed')
        OR (op = 'revert' AND state IN ('applied', 'auto_applied'))
    ),
    CONSTRAINT proposal_attempt_check CHECK (attempt >= 0),
    CONSTRAINT proposal_op_attempts_check CHECK (op_attempts >= 0),
    CONSTRAINT proposal_version_check CHECK (version >= 1),
    CONSTRAINT proposal_visibility_check CHECK (visibility IN ('org', 'restricted')),
    CONSTRAINT proposal_confidence_check CHECK (confidence BETWEEN 0 AND 1)
);

CREATE INDEX proposal_pending_expiry_idx ON shell.proposal (state, expires_at)
    WHERE state = 'pending' AND NOT test;
CREATE INDEX proposal_op_idx ON shell.proposal (op, last_attempt_at) WHERE op IS NOT NULL;
CREATE INDEX proposal_source_idx ON shell.proposal (source_ref, created_at DESC);
CREATE INDEX proposal_target_idx ON shell.proposal (target_id, state);
CREATE INDEX proposal_created_idx ON shell.proposal (created_at DESC, id DESC);
CREATE INDEX proposal_reviewers_idx ON shell.proposal USING gin (reviewers);

CREATE TABLE shell.proposal_transition (
    proposal_id uuid NOT NULL REFERENCES shell.proposal (id) ON DELETE CASCADE,
    seq bigint NOT NULL,
    from_state text NOT NULL,
    to_state text NOT NULL,
    actor jsonb NOT NULL,
    at timestamptz NOT NULL,
    note text NULL,
    PRIMARY KEY (proposal_id, seq),
    CONSTRAINT proposal_transition_from_state_check CHECK (
        from_state IN ('pending', 'approved', 'applied', 'failed', 'rejected', 'expired', 'withdrawn', 'auto_applied', 'reverted')
    ),
    CONSTRAINT proposal_transition_to_state_check CHECK (
        to_state IN ('pending', 'approved', 'applied', 'failed', 'rejected', 'expired', 'withdrawn', 'auto_applied', 'reverted')
    ),
    CONSTRAINT proposal_transition_seq_check CHECK (seq >= 1)
);

CREATE TABLE shell.run_counter (
    source_ref text NOT NULL,
    kind text NOT NULL,
    count bigint NOT NULL,
    PRIMARY KEY (source_ref, kind),
    CONSTRAINT run_counter_count_check CHECK (count >= 0)
);
