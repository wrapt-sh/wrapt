-- ask, ask_turn: Home's Ask (ADR-0129, plan home-launchpad E5, HL2). A person's question about the
-- company, answered on the server by a model with read-only tools under a short-lived agent grant.
-- One `ask` row per question; one `ask_turn` row per turn (the first question and at most five
-- follow-ups). The transcript (the provider messages, one per ask) and the sources (every ref the
-- answers depend on, at most 2,000) are never served: every read checks the project, the classes
-- the transcript has seen and every source against the reader's current access. `generation`
-- fences the turn task's writes: every admission and an erasure bump it, and a write of a task
-- admitted with an older one matches no row. An ask is its author's only, has no graph ref and
-- emits no event. Deleted whole 30 days after the first question (`expires_at`, sweeper rule
-- `shell.ask`). Times come from the injected clock.
-- Qualify every object with the crate's schema (shell.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE shell.ask (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    project_id uuid NOT NULL,
    state text NOT NULL,
    transcript jsonb NULL,
    classes_seen text[] NOT NULL DEFAULT '{}',
    sources text[] NOT NULL DEFAULT '{}',
    citations text[] NOT NULL DEFAULT '{}',
    cancel_requested boolean NOT NULL DEFAULT false,
    closed boolean NOT NULL DEFAULT false,
    generation bigint NOT NULL DEFAULT 1,
    instance_id text NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CONSTRAINT ask_state_check CHECK (state IN ('running', 'answered', 'failed', 'canceled')),
    CONSTRAINT ask_sources_check CHECK (cardinality(sources) <= 2000),
    CONSTRAINT ask_expires_check CHECK (expires_at > created_at)
);

-- One running answer per person, across asks and instances (`409 ask_running`).
CREATE UNIQUE INDEX ask_one_running_idx ON shell.ask (user_id) WHERE state = 'running';
-- The recent-questions list.
CREATE INDEX ask_user_created_idx ON shell.ask (user_id, created_at DESC);
-- The retention rule.
CREATE INDEX ask_created_idx ON shell.ask (created_at);

CREATE TABLE shell.ask_turn (
    ask_id uuid NOT NULL REFERENCES shell.ask (id) ON DELETE CASCADE,
    seq bigint NOT NULL,
    question text NOT NULL,
    context_refs text[] NOT NULL DEFAULT '{}',
    state text NOT NULL,
    steps jsonb NOT NULL DEFAULT '[]',
    answer_md text NULL,
    error_code text NULL,
    provenance jsonb NULL,
    grant_id uuid NULL,
    started_at timestamptz NOT NULL,
    finished_at timestamptz NULL,
    PRIMARY KEY (ask_id, seq),
    CONSTRAINT ask_turn_seq_check CHECK (seq BETWEEN 1 AND 6),
    CONSTRAINT ask_turn_question_check CHECK (char_length(question) BETWEEN 1 AND 4000),
    CONSTRAINT ask_turn_context_check CHECK (cardinality(context_refs) <= 10),
    CONSTRAINT ask_turn_state_check CHECK (state IN ('running', 'answered', 'failed', 'canceled'))
);

-- The hourly limit counts a person's turns started in the last hour.
CREATE INDEX ask_turn_started_idx ON shell.ask_turn (started_at);
