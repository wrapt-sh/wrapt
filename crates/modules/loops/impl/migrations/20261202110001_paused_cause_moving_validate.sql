-- paused_cause_moving_validate: validates the widened pause cause CHECK in its own transaction,
-- so the NOT VALID add never holds a blocking validation (squawk constraint-missing-not-valid).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE loops.loop VALIDATE CONSTRAINT loop_paused_cause_check;
