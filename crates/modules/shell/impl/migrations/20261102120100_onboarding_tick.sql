-- First-run checklist ticks (ADR-0109, OB1): the optional steps a person reports as done
-- themselves, today only Granola sharing. Required steps are read from integrations, never ticked.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE shell.onboarding_tick (
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    step_id text NOT NULL,
    ticked_at timestamptz NOT NULL,
    PRIMARY KEY (user_id, step_id),
    CONSTRAINT onboarding_tick_step_check CHECK (step_id IN ('granola'))
);
