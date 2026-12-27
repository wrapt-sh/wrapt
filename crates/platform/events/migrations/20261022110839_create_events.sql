-- create_events: the event outbox, the feed sequence, consumer cursors, dead letters, dedupe and the activity feed of ADR-0006.
-- Qualify every object with the crate's schema (events.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Weekly range partitions are created ahead by the partition maintenance job (partitions.rs); the
-- default partition means a write never fails before it has run.
-- schema_version is smallint on purpose (ADR-0006): a payload version counts in single digits and
-- the column sits on every row of the hottest table.
CREATE TABLE events.outbox (
    id uuid NOT NULL,
    occurred_at timestamptz NOT NULL DEFAULT now(),
    type text NOT NULL,
    -- squawk-ignore prefer-bigint-over-smallint
    schema_version smallint NOT NULL,
    module text NOT NULL,
    actor jsonb NOT NULL,
    subject_ref text NOT NULL,
    subject_id uuid NOT NULL,
    subject_version bigint,
    payload jsonb NOT NULL,
    acl jsonb NOT NULL,
    causation_id uuid,
    facets jsonb,
    client_key text,
    traceparent text,
    correlation_id uuid NOT NULL,
    feed_seq bigint,
    published_at timestamptz,
    PRIMARY KEY (id, occurred_at)
) PARTITION BY RANGE (occurred_at);

CREATE TABLE events.outbox_default PARTITION OF events.outbox DEFAULT;

CREATE INDEX outbox_occurred_at_id_idx ON events.outbox (occurred_at, id) WHERE feed_seq IS NULL;
CREATE INDEX outbox_feed_seq_idx ON events.outbox (feed_seq);

CREATE SEQUENCE events.feed_seq;

CREATE TABLE events.consumer (
    name text PRIMARY KEY,
    last_feed_seq bigint NOT NULL DEFAULT 0,
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'blocked')),
    blocked_reason text CHECK (blocked_reason IN ('failed', 'unsupported')),
    last_error text,
    updated_at timestamptz NOT NULL DEFAULT now()
) WITH (fillfactor = 70, autovacuum_vacuum_scale_factor = 0.01);

CREATE TABLE events.dead_letter (
    id uuid PRIMARY KEY,
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    feed_seq bigint NOT NULL,
    reason text NOT NULL CHECK (reason IN ('failed', 'unsupported')),
    error text NOT NULL,
    attempts bigint NOT NULL,
    parked_at timestamptz NOT NULL DEFAULT now(),
    resolved_at timestamptz,
    UNIQUE (consumer, event_id)
);

CREATE TABLE events.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);

CREATE TABLE events.activity (
    id uuid PRIMARY KEY,
    event_id uuid NOT NULL,
    occurred_at timestamptz NOT NULL,
    subject_id uuid NOT NULL,
    subject_ref text NOT NULL,
    related_ids uuid[] NOT NULL DEFAULT '{}',
    actor jsonb NOT NULL,
    actor_user_id uuid NOT NULL,
    kind text NOT NULL,
    data jsonb NOT NULL,
    summary text NOT NULL,
    notable boolean NOT NULL DEFAULT false,
    coalesce_key text,
    visibility text NOT NULL,
    acl_principals uuid[] NOT NULL,
    data_class text
);

CREATE INDEX activity_subject_id_occurred_at_idx ON events.activity (subject_id, occurred_at DESC);
CREATE INDEX activity_related_ids_idx ON events.activity USING gin (related_ids);
CREATE INDEX activity_occurred_at_notable_idx ON events.activity (occurred_at DESC) WHERE notable;
CREATE INDEX activity_subject_id_coalesce_key_occurred_at_idx
    ON events.activity (subject_id, coalesce_key, occurred_at DESC) WHERE coalesce_key IS NOT NULL;
