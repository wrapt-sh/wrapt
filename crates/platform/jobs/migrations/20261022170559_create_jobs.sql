-- create_jobs: the job queue, the schedules, the deploy-time reconcile marker and the singleton leases of ADR-0007 (plan KR6, D2).
-- Qualify every object with the crate's schema (jobs.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- No column has a clock default: every time comes from the injected clock and is passed in
-- (plan D3), so tests with a manual clock see consistent values.

CREATE TABLE jobs.queue (
    name text PRIMARY KEY CHECK (name ~ '^[a-z][a-z0-9_]*$'),
    max_concurrency bigint NOT NULL CHECK (max_concurrency >= 0),
    paused boolean NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL
);

CREATE TABLE jobs.job (
    id uuid PRIMARY KEY,
    queue text NOT NULL REFERENCES jobs.queue (name),
    kind text NOT NULL,
    args jsonb NOT NULL,
    state text NOT NULL CHECK (state IN ('available', 'running', 'retryable', 'completed', 'cancelled', 'discarded')),
    -- priority is smallint on purpose (ADR-0007): 0 (highest) to 4.
    -- squawk-ignore prefer-bigint-over-smallint
    priority smallint NOT NULL DEFAULT 2 CHECK (priority BETWEEN 0 AND 4),
    attempt bigint NOT NULL DEFAULT 0,
    max_attempts bigint NOT NULL DEFAULT 20 CHECK (max_attempts >= 1),
    run_at timestamptz NOT NULL,
    unique_key text,
    ordering_key text,
    -- The job's position in its ordering key's line, assigned at enqueue (plan D8).
    ordering_seq bigint,
    -- The schedule that fired the job, for the overlap policy (plan D12).
    schedule_name text,
    progress jsonb,
    lease_until timestamptz,
    worker_id text,
    cancel_requested boolean NOT NULL DEFAULT false,
    actor jsonb NOT NULL,
    correlation_id uuid NOT NULL,
    errors jsonb NOT NULL DEFAULT '[]',
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    finished_at timestamptz,
    CONSTRAINT job_ordering_seq_check CHECK ((ordering_key IS NULL) = (ordering_seq IS NULL))
) WITH (fillfactor = 70, autovacuum_vacuum_scale_factor = 0.01);

CREATE INDEX job_fetch_idx ON jobs.job (queue, priority, run_at, id) WHERE state IN ('available', 'retryable');

CREATE UNIQUE INDEX job_unique_idx ON jobs.job (unique_key)
    WHERE unique_key IS NOT NULL AND state IN ('available', 'retryable', 'running');

-- The concurrency count and the reaper.
CREATE INDEX job_running_idx ON jobs.job (queue, lease_until) WHERE state = 'running';

-- The next position of a key is computed over every row with that key, whatever its state.
CREATE INDEX job_ordering_seq_idx ON jobs.job (ordering_key, ordering_seq) WHERE ordering_key IS NOT NULL;

-- At most one running job per ordering key, whatever the queue or code path (plan D8).
CREATE UNIQUE INDEX job_ordering_running_idx ON jobs.job (ordering_key)
    WHERE ordering_key IS NOT NULL AND state = 'running';

CREATE INDEX job_schedule_idx ON jobs.job (schedule_name)
    WHERE schedule_name IS NOT NULL AND state IN ('available', 'retryable', 'running');

-- Retention (the jobs.purge job).
CREATE INDEX job_finished_idx ON jobs.job (finished_at) WHERE state IN ('completed', 'cancelled', 'discarded');

CREATE TABLE jobs.schedule (
    id uuid PRIMARY KEY,
    name text NOT NULL UNIQUE,
    -- 'static' rows are owned by code and reconciled by the deploy step; 'dynamic' rows belong to
    -- modules (the Loops API, a later package).
    source text NOT NULL CHECK (source IN ('static', 'dynamic')),
    cron text NOT NULL,
    timezone text NOT NULL,
    kind text NOT NULL,
    args jsonb NOT NULL,
    queue text REFERENCES jobs.queue (name),
    owner_ref text,
    enabled boolean NOT NULL DEFAULT true,
    misfire text NOT NULL DEFAULT 'run_once' CHECK (misfire IN ('run_once', 'skip')),
    overlap text NOT NULL DEFAULT 'skip' CHECK (overlap IN ('skip', 'queue', 'cancel_previous')),
    next_run_at timestamptz NOT NULL,
    -- Wall-clock times in the schedule's zone, `YYYY-MM-DDTHH:MM:SS` (plan D12): the last
    -- occurrence the scheduler consumed and the one `next_run_at` is the instant of.
    last_fire_local text,
    next_fire_local text NOT NULL,
    last_run_at timestamptz,
    actor jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL
);

CREATE INDEX schedule_due_idx ON jobs.schedule (next_run_at) WHERE enabled;

-- The generation of the last deploy-time reconcile (plan D3): one row, id = 1.
CREATE TABLE jobs.reconcile (
    id bigint PRIMARY KEY CHECK (id = 1),
    generation bigint NOT NULL,
    reconciled_at timestamptz NOT NULL,
    reconciled_by text NOT NULL
);

-- Leader leases (plan D11).
CREATE TABLE jobs.singleton (
    name text PRIMARY KEY,
    holder text NOT NULL,
    epoch bigint NOT NULL,
    lease_until timestamptz NOT NULL,
    acquired_at timestamptz NOT NULL,
    heartbeat_at timestamptz NOT NULL
);
