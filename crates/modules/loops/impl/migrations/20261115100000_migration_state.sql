-- migration_state: the one-time marker of the Loops project backfill's grant pass (ADR-0112
-- "Agents and tokens", PJ5 review B1). Expand only: a new table nothing reads before the job runs.
-- `done` is written when every existing worker run's grant has been bound to the run's project.
-- Qualify every object with the crate's schema (loops.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE loops.migration_state (
    key text PRIMARY KEY CHECK (key ~ '^[a-z][a-z0-9_]{1,59}$'),
    state text NOT NULL CHECK (state IN ('running', 'done')),
    updated_at timestamptz NOT NULL DEFAULT now()
);
