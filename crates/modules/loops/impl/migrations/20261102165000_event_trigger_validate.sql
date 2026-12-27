-- event_trigger_validate: validates the widened kind check in its own transaction (CM5), after the
-- NOT VALID constraint of 20261102160000_event_trigger.sql.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE loops.trigger VALIDATE CONSTRAINT trigger_kind_check;
