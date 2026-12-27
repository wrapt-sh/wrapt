-- series_rules_followups: series settings, the keyword and series decision reasons, the stored
-- follow-up answers and the task status mirror (CC3 plan D8, D12).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- What a series does to the import of its occurrences (MTG-FR-13 step 1 and step 4), whether it
-- creates tasks on its own (MTG-FR-47), and who changed it last.
ALTER TABLE meetings.series
    ADD COLUMN import_mode text NOT NULL DEFAULT 'default',
    ADD COLUMN one_on_one_standard boolean NOT NULL DEFAULT false,
    ADD COLUMN auto_create_tasks boolean NOT NULL DEFAULT false,
    ADD COLUMN version bigint NOT NULL DEFAULT 1,
    ADD COLUMN updated_by uuid;

ALTER TABLE meetings.series
    ADD CONSTRAINT series_import_mode_check CHECK (import_mode IN
        ('default', 'private', 'skip')) NOT VALID;

-- Two new reasons: a keyword rule (step 5) and a series rule (step 1).
ALTER TABLE meetings.meeting
    ADD CONSTRAINT meeting_decision_reason_v2_check CHECK (decision_reason IN
        ('private_event', 'opt_out_marker', 'one_on_one', 'manual_skip', 'declined',
         'objection', 'hosted_by_others', 'keyword_rule', 'series_rule')) NOT VALID;
-- squawk-ignore ban-drop-constraint
ALTER TABLE meetings.meeting DROP CONSTRAINT meeting_decision_reason_check;

-- The state of the task behind an item (open, done, canceled), mirrored from Tasks' status
-- category; the owner confidence the model gave (auto-create reads it).
ALTER TABLE meetings.action_item
    ADD COLUMN task_status text,
    ADD COLUMN owner_confidence double precision;

ALTER TABLE meetings.action_item
    ADD CONSTRAINT action_item_task_status_check CHECK (task_status IN
        ('open', 'done', 'canceled')) NOT VALID;

-- What a meeting's insights say became of each open item of the previous occurrence. The
-- evidence is stored as time spans, like every artefact (ADR-0043).
CREATE TABLE meetings.action_item_followup (
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    previous_action_item_id uuid NOT NULL REFERENCES meetings.action_item (id),
    status text NOT NULL CHECK (status IN ('done', 'still_open', 'dropped')),
    evidence_spans jsonb NOT NULL DEFAULT '[]',
    prompt_version text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (meeting_id, previous_action_item_id)
);
