-- create_web: the DT5a tables of the web module (ADR-0002, ADR-0003, plan DT5 D2, D3, D4, D7).
-- Goals and virtual events are keyed by slug within a property (PRD-06 §7); channel rule sets
-- are immutable and versioned; a session rebuild is a request the web job walks day by day.
-- `property_id` is the analytics property id (smallint, the ClickHouse `UInt16`); it is not a
-- foreign key because only `identity."user"` and `graph.entity` may be referenced across
-- schemas (ADR-0003); the web service resolves it through the analytics property directory.
-- A smallint id is plenty (a company has tens of properties), so squawk's bigint rule is
-- ignored on those columns; rule-set versions and rebuild day counts (at most about 760 days)
-- stay small too, so `integer` is ignored there. Enums are text plus CHECK.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE web.virtual_event (
    id uuid PRIMARY KEY,
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL,
    slug text NOT NULL CHECK (slug ~ '^[a-z][a-z0-9_]{0,63}$'),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 120),
    description text NOT NULL DEFAULT '' CHECK (char_length(description) <= 500),
    event text NOT NULL CHECK (event IN ('$click', '$form_submit')),
    rules jsonb NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    UNIQUE (property_id, slug),
    UNIQUE (property_id, id)
);

CREATE TABLE web.goal (
    id uuid PRIMARY KEY,
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL,
    slug text NOT NULL CHECK (slug ~ '^[a-z][a-z0-9_]{0,63}$'),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 120),
    description text NOT NULL DEFAULT '' CHECK (char_length(description) <= 500),
    kind text NOT NULL CHECK (kind IN ('event', 'path', 'virtual_event')),
    -- The event and path kinds; a virtual-event goal keeps its relation in the column below.
    definition jsonb,
    virtual_event_id uuid,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    UNIQUE (property_id, slug),
    CHECK ((kind = 'virtual_event') = (virtual_event_id IS NOT NULL)),
    CHECK ((kind = 'virtual_event') = (definition IS NULL)),
    -- The virtual event must belong to the same property as the goal.
    FOREIGN KEY (property_id, virtual_event_id)
        REFERENCES web.virtual_event (property_id, id)
);

CREATE INDEX goal_virtual_event_idx ON web.goal (virtual_event_id)
WHERE virtual_event_id IS NOT NULL;

-- Rule sets are immutable; saving inserts the next version (D4).
CREATE TABLE web.channel_rule_set (
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL,
    -- squawk-ignore prefer-bigint-over-int
    version integer NOT NULL CHECK (version >= 2),
    rules jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    PRIMARY KEY (property_id, version)
);

-- The active version per property; a property without a row uses the built-in version 1.
CREATE TABLE web.channel_rules_active (
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint PRIMARY KEY,
    -- squawk-ignore prefer-bigint-over-int
    version integer NOT NULL CHECK (version >= 2),
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_via jsonb NOT NULL,
    FOREIGN KEY (property_id, version) REFERENCES web.channel_rule_set (property_id, version)
);

-- A request to re-materialise a property's sessions for a day range (D7).
CREATE TABLE web.session_rebuild (
    id uuid PRIMARY KEY,
    -- squawk-ignore prefer-bigint-over-smallint
    property_id smallint NOT NULL,
    from_day date NOT NULL,
    to_day date NOT NULL,
    status text NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'running', 'done', 'failed', 'cancelled')),
    -- squawk-ignore prefer-bigint-over-int
    days_done integer NOT NULL DEFAULT 0 CHECK (days_done >= 0),
    -- squawk-ignore prefer-bigint-over-int
    days_total integer NOT NULL CHECK (days_total >= 1),
    error text,
    -- The `web.sessions_rebuild` job; its terminal states are reconciled into this row.
    job_id uuid,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    finished_at timestamptz,
    CHECK (from_day <= to_day)
);

CREATE INDEX session_rebuild_property_idx ON web.session_rebuild (property_id, created_at DESC);

-- One queued or running rebuild per property (D7, `409 rebuild_in_progress`).
CREATE UNIQUE INDEX session_rebuild_active_idx ON web.session_rebuild (property_id)
WHERE status IN ('queued', 'running');
