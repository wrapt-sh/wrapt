-- event_trigger: a loop can start on a platform event (CM5 A, ADR-0056, LOOP-FR-16). A trigger of
-- kind `event` names the event types it listens to and an equality filter over the payload; the
-- run it starts keeps a content-free context (event id, type, subject) for the executor and the
-- agent prompt.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE loops.trigger DROP CONSTRAINT trigger_kind_check;
ALTER TABLE loops.trigger
    ADD CONSTRAINT trigger_kind_check CHECK (kind IN ('cron', 'manual', 'event')) NOT VALID;

ALTER TABLE loops.trigger ADD COLUMN event_types text[] NOT NULL DEFAULT '{}';
ALTER TABLE loops.trigger ADD COLUMN event_filter jsonb NOT NULL DEFAULT '{}';
ALTER TABLE loops.run ADD COLUMN trigger_context jsonb;
