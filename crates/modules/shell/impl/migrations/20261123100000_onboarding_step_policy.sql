-- First-run checklist policy (OS6e, ADR-0120 section 8): per instance, each onboarding step is
-- `required`, `optional` or `off`. No row means `optional`. The marker table holds at most one
-- row: the start-up backfill (workplace_shell::backfill_onboarding_policy) inserts it once, and
-- only the call that inserted it may write the company defaults. This migration reads no other
-- schema (ADR-0002); expand-only (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE shell.onboarding_step_policy (
    step_id text PRIMARY KEY,
    policy text NOT NULL,
    updated_at timestamptz NOT NULL,
    CONSTRAINT onboarding_step_policy_policy_check CHECK (policy IN ('required', 'optional', 'off')),
    CONSTRAINT onboarding_step_policy_step_check CHECK (length(step_id) BETWEEN 1 AND 64)
);

CREATE TABLE shell.onboarding_policy_init (
    one boolean PRIMARY KEY DEFAULT true,
    initialised_at timestamptz NOT NULL,
    CONSTRAINT onboarding_policy_init_one_check CHECK (one)
);
