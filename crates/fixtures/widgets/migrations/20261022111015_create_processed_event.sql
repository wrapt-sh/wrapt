-- create_processed_event: the dedupe table and a tally table for the events consumer tests (ADR-0006).
-- Qualify every object with the crate's schema (fx_widgets.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE fx_widgets.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);

CREATE TABLE fx_widgets.tally (
    event_type text PRIMARY KEY,
    n bigint NOT NULL
);
