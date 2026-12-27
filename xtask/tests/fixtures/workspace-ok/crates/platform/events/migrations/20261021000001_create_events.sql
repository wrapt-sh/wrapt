-- Create the events outbox.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE events.outbox (
    id uuid PRIMARY KEY,
    event_type text NOT NULL
);
