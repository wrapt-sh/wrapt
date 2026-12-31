-- queue: the records whose documents the index must read again. A line waits until its record has
-- been indexed. Lines of a plugin that is away wait without holding back the lines of others.
-- Lines are written by `wrapt_api_v1.search_queue` only.
-- Qualify every object with the crate's schema (search.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE search.queue (
    -- Whose provider has the documents.
    module text NOT NULL,
    entity_id uuid NOT NULL,
    -- Whether the record itself is indexed. False: it belongs to another module, and only the
    -- records its events touched are.
    itself boolean NOT NULL,
    -- The events of the record for which the provider is asked what else they touched.
    events text[] NOT NULL DEFAULT '{}',
    -- Changes with every call, so a line that was asked for again while it was worked on stays.
    turn uuid NOT NULL,
    queued_at timestamptz NOT NULL,
    -- When it is tried next, after how many attempts that failed, and the last failure.
    due_at timestamptz NOT NULL,
    attempts bigint NOT NULL DEFAULT 0,
    last_error text,
    PRIMARY KEY (module, entity_id)
);

CREATE INDEX queue_module_due_at_idx ON search.queue (module, due_at);

-- A line lives for moments: vacuum by count, not by share of a nearly empty table.
ALTER TABLE search.queue SET (
    fillfactor = 70,
    autovacuum_vacuum_threshold = 1000,
    autovacuum_vacuum_scale_factor = 0
);
