-- workflows: durable workflow runs, committed step records and early signals (ADR-0007, SV9 D2-D9).
-- Qualify every object with the crate's schema (jobs.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- No clock defaults: every timestamp comes from the jobs handle's injected clock (SV9 D15).
ALTER TABLE jobs.job ADD COLUMN workflow_run_id uuid, ADD COLUMN step text;
-- The existing job table's index is built concurrently in the following migration.

CREATE TABLE jobs.workflow_run (
    id uuid PRIMARY KEY,
    kind text NOT NULL,
    version bigint NOT NULL CHECK (version >= 1),
    subject_ref text NOT NULL,
    state text NOT NULL CHECK (state IN ('running', 'waiting', 'completed', 'failed', 'cancelled')),
    -- While awaiting a signal, this is the step to resume on delivery.
    step text NOT NULL,
    seq bigint NOT NULL CHECK (seq >= 1),
    data jsonb NOT NULL,
    waiting_for text,
    timeout_step text,
    wake_at timestamptz,
    -- The Await's resolved then-job: {step, queue, max_attempts} (SV9 D3, D5).
    resume jsonb,
    deadline timestamptz,
    current_job_id uuid,
    actor jsonb NOT NULL,
    correlation_id uuid NOT NULL,
    error text,
    started_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    finished_at timestamptz
);

CREATE INDEX workflow_run_subject_idx ON jobs.workflow_run (subject_ref);
CREATE INDEX workflow_run_live_idx ON jobs.workflow_run (kind, state, version)
    WHERE state IN ('running', 'waiting');

CREATE TABLE jobs.workflow_step (
    run_id uuid NOT NULL REFERENCES jobs.workflow_run (id),
    seq bigint NOT NULL,
    step text NOT NULL,
    -- Fence records use attempt 0 (SV9 D6, D7, D9).
    attempt bigint NOT NULL,
    state text NOT NULL CHECK (state IN ('committed', 'failed', 'cancelled')),
    -- Committed: {next, data, jobs: [{step, queue, max_attempts}, ...]} (SV9 D3).
    outcome jsonb,
    error text,
    job_id uuid NOT NULL,
    started_at timestamptz NOT NULL,
    finished_at timestamptz NOT NULL,
    applied_at timestamptz,
    PRIMARY KEY (run_id, seq)
);

CREATE TABLE jobs.workflow_signal (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES jobs.workflow_run (id),
    name text NOT NULL,
    payload jsonb NOT NULL,
    actor jsonb NOT NULL,
    received_at timestamptz NOT NULL,
    consumed_at timestamptz,
    consumed_seq bigint
);

CREATE INDEX workflow_signal_pending_idx ON jobs.workflow_signal (run_id, name, received_at, id)
    WHERE consumed_at IS NULL;
CREATE INDEX workflow_signal_run_idx ON jobs.workflow_signal (run_id);
