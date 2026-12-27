-- insight_pipeline: what the meetings.process steps hand to each other and what Tasks has still to
-- be told (CC2 plan D9, D13). The validated model output waits on its run until insights_persist
-- applies it; mentions are kept so a regeneration can remove the links it no longer supports; an
-- action item's `c1_pending` tells the suggestion step (G4.6) which C1 call is still owed; `clear` is
-- the excerpt clearing a retention purge owes an accepted task (plan D12, D19).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.insight_run
    ADD COLUMN output jsonb,
    ADD COLUMN stats jsonb NOT NULL DEFAULT '{}',
    ADD COLUMN applied_at timestamptz;

ALTER TABLE meetings.action_item
    ADD COLUMN c1_pending text
        CONSTRAINT action_item_c1_pending_check CHECK (c1_pending IN ('update', 'dismiss', 'clear'));

CREATE TABLE meetings.mention (
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    entity_id uuid NOT NULL,
    ref text NOT NULL,
    evidence_spans jsonb NOT NULL DEFAULT '[]',
    current boolean NOT NULL DEFAULT true,
    linked boolean NOT NULL DEFAULT false,
    run_id uuid REFERENCES meetings.insight_run (id),
    PRIMARY KEY (meeting_id, entity_id)
);
