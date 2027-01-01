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

-- The notes that people write together, one for each counter: the changes, what they came to, whose
-- browser made them, which program has the notes open, and what the plugin itself asks of it. The
-- tables are those of the document engine (`wrapt_collab::ddl`).
CREATE TABLE counters.doc_update (
    seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    doc_id uuid NOT NULL REFERENCES counters.counter (id) ON DELETE CASCADE,
    update bytea NOT NULL CHECK (octet_length(update) <= 20971520),
    actor_ids uuid[] NOT NULL,
    agent_edit_id uuid,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX doc_update_doc_seq ON counters.doc_update (doc_id, seq);

CREATE TABLE counters.doc_snapshot (
    doc_id uuid PRIMARY KEY REFERENCES counters.counter (id) ON DELETE CASCADE,
    upto_seq bigint NOT NULL,
    state bytea NOT NULL,
    state_vector bytea NOT NULL,
    created_at timestamptz NOT NULL
);

CREATE TABLE counters.doc_client (
    doc_id uuid NOT NULL REFERENCES counters.counter (id) ON DELETE CASCADE,
    client_id bigint NOT NULL,
    actor_id uuid NOT NULL,
    seen_at timestamptz NOT NULL,
    PRIMARY KEY (doc_id, client_id)
);

CREATE TABLE counters.collab_leader (
    id bigint PRIMARY KEY CHECK (id = 1),
    epoch bigint NOT NULL,
    instance text NOT NULL,
    acquired_at timestamptz NOT NULL
);

CREATE TABLE counters.doc_request (
    id uuid PRIMARY KEY,
    doc_id uuid NOT NULL REFERENCES counters.counter (id) ON DELETE CASCADE,
    kind text NOT NULL,
    body jsonb NOT NULL,
    caller jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    deadline timestamptz NOT NULL,
    result jsonb,
    finished_at timestamptz
);
CREATE INDEX doc_request_created ON counters.doc_request (created_at);
CREATE INDEX doc_request_doc_idx ON counters.doc_request (doc_id);
