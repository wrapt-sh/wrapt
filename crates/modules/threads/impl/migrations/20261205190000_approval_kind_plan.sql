-- approval_kind_plan: an approval can ask for a plan (threads-composer TC5, ADR-0052 amendment
-- 2026-12-05): the agent's `ExitPlanMode` becomes a `plan` approval with the plan as its request.
-- The `kind` CHECK grows: it is re-added NOT VALID, then validated (every existing row satisfies
-- the wider set).
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE threads.approval DROP CONSTRAINT approval_kind_check;
ALTER TABLE threads.approval
    ADD CONSTRAINT approval_kind_check CHECK (kind IN ('tool', 'question', 'plan')) NOT VALID;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE threads.approval VALIDATE CONSTRAINT approval_kind_check;
