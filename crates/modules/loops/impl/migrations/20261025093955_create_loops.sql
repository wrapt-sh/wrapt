-- create_loops: the Loops module's tables (AG7, PRD-05 §7, ADR-0056).
-- A loop is the stable entity (L-n); each of its definitions is an immutable version once
-- published; a run records one execution of a version (child ref L-n/run-m). Enums are text plus
-- CHECK. `current_version_id`, `draft_version_id`, `last_run_id` and `run.loop_version_id` are
-- plain uuid columns kept consistent by the service in the writing transaction.
-- The `integer` counters (versions, consecutive failures, attempts and a run's usage counts) are
-- bounded by the run limits and the auto-pause rule, far below 2^31, so squawk's bigint rule is
-- ignored on those columns.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE loops.loop (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    version bigint NOT NULL DEFAULT 1,
    visibility text NOT NULL DEFAULT 'org' CHECK (visibility IN ('org', 'restricted')),
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_class text,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    deleted_at timestamptz,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 200),
    owner_id uuid NOT NULL REFERENCES identity."user" (id),
    task_ref text,
    status text NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'active', 'paused', 'archived')),
    paused_reason text CHECK (char_length(paused_reason) <= 500),
    paused_cause text CHECK (paused_cause IN ('manual', 'auto_failures', 'permission_revoked', 'frozen')),
    paused_at timestamptz,
    pause_cancel_running boolean NOT NULL DEFAULT false,
    current_version_id uuid,
    draft_version_id uuid,
    -- squawk-ignore prefer-bigint-over-int
    consecutive_failures integer NOT NULL DEFAULT 0,
    last_run_id uuid,
    last_run_status text,
    last_run_at timestamptz,
    schedule_generation bigint NOT NULL DEFAULT 0,
    schedule_synced_generation bigint NOT NULL DEFAULT 0
);

CREATE INDEX loop_status_idx ON loops.loop (status) WHERE deleted_at IS NULL;
CREATE INDEX loop_owner_idx ON loops.loop (owner_id) WHERE deleted_at IS NULL;

CREATE TABLE loops.loop_version (
    id uuid PRIMARY KEY,
    loop_id uuid NOT NULL REFERENCES loops.loop (id),
    -- squawk-ignore prefer-bigint-over-int
    version integer NOT NULL CHECK (version >= 1),
    state text NOT NULL CHECK (state IN ('draft', 'published', 'superseded')),
    instructions text NOT NULL DEFAULT '' CHECK (char_length(instructions) <= 20000),
    class text NOT NULL CHECK (class IN ('workflow', 'agent', 'sandbox')),
    template text,
    agent text CHECK (agent IN ('claude', 'codex')),
    model text,
    effort text,
    inputs jsonb NOT NULL DEFAULT '{}',
    reads jsonb NOT NULL DEFAULT '{}',
    writes text[] NOT NULL DEFAULT '{}',
    allowed_tools text[] NOT NULL DEFAULT '{}',
    policies jsonb NOT NULL DEFAULT '{}',
    task_mode text NOT NULL DEFAULT 'suggest' CHECK (task_mode IN ('suggest', 'create')),
    outbound jsonb NOT NULL DEFAULT '[]',
    output jsonb NOT NULL DEFAULT '{}',
    limits jsonb NOT NULL DEFAULT '{}',
    concurrency jsonb NOT NULL DEFAULT '{}',
    retry jsonb NOT NULL DEFAULT '{}',
    alert_recipients uuid[] NOT NULL DEFAULT '{}',
    machine jsonb NOT NULL DEFAULT 'null',
    skills text[] NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    published_at timestamptz,
    published_by uuid REFERENCES identity."user" (id),
    UNIQUE (loop_id, version)
);

-- At most one draft and one published version per loop.
CREATE UNIQUE INDEX loop_version_one_draft_idx ON loops.loop_version (loop_id) WHERE state = 'draft';
CREATE UNIQUE INDEX loop_version_one_published_idx ON loops.loop_version (loop_id) WHERE state = 'published';

CREATE TABLE loops.trigger (
    id uuid PRIMARY KEY,
    loop_version_id uuid NOT NULL REFERENCES loops.loop_version (id),
    kind text NOT NULL CHECK (kind IN ('cron', 'manual')),
    cron text,
    timezone text,
    catch_up text NOT NULL DEFAULT 'none' CHECK (catch_up IN ('none', 'last_only')),
    precondition text
);

CREATE INDEX trigger_version_idx ON loops.trigger (loop_version_id);

CREATE TABLE loops.run (
    id uuid PRIMARY KEY,
    loop_id uuid NOT NULL REFERENCES loops.loop (id),
    loop_version_id uuid NOT NULL REFERENCES loops.loop_version (id),
    number bigint NOT NULL,
    trigger_kind text NOT NULL,
    trigger_key text NOT NULL,
    mode text NOT NULL DEFAULT 'normal' CHECK (mode IN ('normal', 'test')),
    status text NOT NULL DEFAULT 'queued' CHECK (status IN
        ('queued', 'running', 'succeeded', 'needs_review', 'failed', 'skipped', 'cancelled', 'timed_out', 'test')),
    skip_reason text,
    queued_at timestamptz NOT NULL,
    started_at timestamptz,
    finished_at timestamptz,
    deadline_at timestamptz,
    summary text CHECK (char_length(summary) <= 500),
    result jsonb,
    error_class text CHECK (error_class IN
        ('permission_revoked', 'invalid_definition', 'limit_exceeded', 'timeout', 'refusal',
         'precondition_error', 'executor_error')),
    error_message text CHECK (char_length(error_message) <= 500),
    thread_ref text,
    capacity_bucket text,
    -- squawk-ignore prefer-bigint-over-int
    attempt integer NOT NULL DEFAULT 0,
    workflow_run_id uuid,
    grant_id uuid,
    requested_by uuid REFERENCES identity."user" (id),
    content_acl uuid[] NOT NULL DEFAULT '{}',
    content_classes text[] NOT NULL DEFAULT '{}',
    -- squawk-ignore prefer-bigint-over-int
    tool_calls integer NOT NULL DEFAULT 0,
    -- squawk-ignore prefer-bigint-over-int
    proposals integer NOT NULL DEFAULT 0,
    -- squawk-ignore prefer-bigint-over-int
    task_creates integer NOT NULL DEFAULT 0,
    -- squawk-ignore prefer-bigint-over-int
    writes integer NOT NULL DEFAULT 0,
    -- squawk-ignore prefer-bigint-over-int
    turns integer NOT NULL DEFAULT 0,
    usage jsonb NOT NULL DEFAULT '{}',
    UNIQUE (loop_id, number),
    UNIQUE (loop_id, trigger_key)
);

CREATE INDEX run_loop_status_idx ON loops.run (loop_id, status);

CREATE TABLE loops.run_event (
    run_id uuid NOT NULL REFERENCES loops.run (id),
    seq bigint NOT NULL,
    at timestamptz NOT NULL,
    kind text NOT NULL,
    payload jsonb NOT NULL DEFAULT '{}' CHECK (octet_length(payload::text) <= 65536),
    PRIMARY KEY (run_id, seq)
);

CREATE TABLE loops.output (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES loops.run (id),
    kind text NOT NULL CHECK (kind IN
        ('entity_create', 'entity_patch', 'draft', 'outbound_action', 'alert', 'pull_request', 'run_report')),
    idempotency_key text NOT NULL UNIQUE,
    tool text,
    target_ref text,
    proposal_ref text,
    state text NOT NULL CHECK (state IN
        ('applied', 'pending', 'accepted', 'edited', 'rejected', 'expired', 'withdrawn', 'failed', 'recorded', 'test')),
    confidence numeric(4, 3),
    resolved_by uuid REFERENCES identity."user" (id),
    reason text,
    edit_diff jsonb,
    preview jsonb,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL
);

CREATE INDEX output_run_idx ON loops.output (run_id);

CREATE TABLE loops.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);
