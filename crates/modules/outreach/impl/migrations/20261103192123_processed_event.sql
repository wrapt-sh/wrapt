-- processed_event: the consumers' dedupe table (harness-events `dedupe`), one row per consumer
-- and event, as `campaigns.processed_event`. The first user is `outreach.draft_closed`.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE outreach.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);
