-- paused_cause_moving: the pause cause `moving` (OV4f, plan D2 step 3): the freeze of a move pauses
-- every active loop with it, and the unfreeze resumes only those.
-- Qualify every object with the crate's schema (loops.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The replacement CHECK admits every value the old one did and adds `moving`, so dropping it
-- removes no guarantee existing rows rely on.
-- squawk-ignore ban-drop-constraint
ALTER TABLE loops.loop DROP CONSTRAINT loop_paused_cause_check;
ALTER TABLE loops.loop
    ADD CONSTRAINT loop_paused_cause_check
    CHECK (paused_cause IN ('manual', 'auto_failures', 'permission_revoked', 'frozen', 'moving')) NOT VALID;
