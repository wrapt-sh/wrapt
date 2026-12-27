-- driver_command_refresh_credentials: a new driver command kind, `refresh_credentials`, that makes
-- the guest fetch its credentials again at once (threads-token-revocation, ADR-0057 control 6).
-- Widens the CHECK on threads.driver_command.kind: the check is re-added NOT VALID, then validated
-- (every existing row satisfies the wider set).
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE threads.driver_command DROP CONSTRAINT driver_command_kind_check;
ALTER TABLE threads.driver_command
    ADD CONSTRAINT driver_command_kind_check CHECK (kind IN
        ('send', 'interrupt', 'approve', 'switch_driver', 'set_permission_mode', 'restart_driver',
         'scrub_credentials', 'refresh_credentials', 'stop')) NOT VALID;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE threads.driver_command VALIDATE CONSTRAINT driver_command_kind_check;
