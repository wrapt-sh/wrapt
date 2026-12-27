-- meeting_held_applied: record whether a meeting's held effects have run, so they run once.
-- Qualify every object with the crate's schema (crm.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- A meeting's held effects (completing a meeting next action, moving the participants' last
-- meeting) run once, when the first fact that establishes the state `held` is applied: a
-- summary that overtakes the held fact must not leave them undone.
ALTER TABLE crm.meeting_state ADD COLUMN held_applied boolean NOT NULL DEFAULT false;

UPDATE crm.meeting_state SET held_applied = true WHERE state = 'held';
