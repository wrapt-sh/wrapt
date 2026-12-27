-- driver_command.release_leases: the `releasing` leases a barrier command (scrub_credentials, stop,
-- restart_driver) was queued to scrub, so its acknowledgement releases exactly those and no newer
-- lease. NULL for commands that scrub nothing.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.driver_command ADD COLUMN release_leases uuid[];
