-- The tables of Counters. Wrapt runs this file in the plugin's own schema, as a role that may
-- touch nothing else. The two foreign keys are the only way out of it that a plugin has.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE counters.counter (
    id uuid PRIMARY KEY,
    -- The key people see, such as CNT-3. Wrapt gives the number.
    key text NOT NULL UNIQUE,
    name text NOT NULL,
    value bigint NOT NULL DEFAULT 0,
    project_id uuid REFERENCES projects.project (id),
    created_by uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL
);

-- Every change. The id is the id of the job that made it, so a job that runs twice counts once.
CREATE TABLE counters.change (
    id uuid PRIMARY KEY,
    counter_id uuid NOT NULL REFERENCES counters.counter (id) ON DELETE CASCADE,
    amount bigint NOT NULL,
    made_by uuid REFERENCES identity."user" (id),
    made_at timestamptz NOT NULL
);
CREATE INDEX change_made_by ON counters.change (made_by);
CREATE INDEX change_counter ON counters.change (counter_id);

-- The events that were handled: an event can arrive twice.
CREATE TABLE counters.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);
