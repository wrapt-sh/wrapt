-- thread_model_controls: the model controls of a thread (threads-composer TC4, ADR-0052 amendment
-- 2026-12-04): a reasoning `effort`, `fast` mode, the `auto` autonomy (Approve for me, ADR-0057
-- control 10) and the `set_model` driver command.
-- Both new columns are cheap: `effort` is nullable (null is the model's default) and `fast` has a
-- constant default. The two CHECKs that grow are re-added NOT VALID, then validated (every
-- existing row satisfies the wider set).
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.thread ADD COLUMN effort text NULL;
ALTER TABLE threads.thread
    ADD CONSTRAINT thread_effort_check CHECK (effort IN ('low', 'medium', 'high', 'xhigh', 'max')) NOT VALID;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE threads.thread VALIDATE CONSTRAINT thread_effort_check;
ALTER TABLE threads.thread ADD COLUMN fast boolean NOT NULL DEFAULT false;

-- squawk-ignore ban-drop-constraint
ALTER TABLE threads.thread DROP CONSTRAINT thread_autonomy_check;
ALTER TABLE threads.thread
    ADD CONSTRAINT thread_autonomy_check CHECK (autonomy IN ('autonomous', 'ask', 'auto')) NOT VALID;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE threads.thread VALIDATE CONSTRAINT thread_autonomy_check;

-- squawk-ignore ban-drop-constraint
ALTER TABLE threads.driver_command DROP CONSTRAINT driver_command_kind_check;
ALTER TABLE threads.driver_command
    ADD CONSTRAINT driver_command_kind_check CHECK (kind IN
        ('send', 'interrupt', 'approve', 'switch_driver', 'set_permission_mode', 'restart_driver',
         'scrub_credentials', 'refresh_credentials', 'set_model', 'stop')) NOT VALID;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE threads.driver_command VALIDATE CONSTRAINT driver_command_kind_check;
