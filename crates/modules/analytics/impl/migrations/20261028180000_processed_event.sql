-- processed_event: the consumer dedupe ledger of this schema (ADR-0006). `analytics.annotations_tasks`
-- records the events it handled here, in the transaction that writes the annotation, so a
-- redelivered event changes nothing.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);
