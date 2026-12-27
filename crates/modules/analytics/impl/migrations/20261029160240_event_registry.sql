-- event_registry: the event registry of PRD-07 (PA-FR-07 to PA-FR-13, ADR-0061 "As built
-- (DT6b)"). `analytics.event_definition` is one event of one identity namespace with its status
-- (draft, active, deprecated, blocked), `analytics.event_property` its typed properties with
-- allowed values, required flag and PII class, and `analytics.tracking_plan_version` the history
-- of a namespace's plan: one row per change, holding the whole plan as it was then and the strict
-- flag. The strict flag of a namespace is the one on its newest version row. The edge reads all
-- of it through the collect snapshot; it never reads these tables.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.event_definition (
    id uuid PRIMARY KEY,
    namespace text NOT NULL,
    name text NOT NULL,
    description text NOT NULL DEFAULT '',
    status text NOT NULL DEFAULT 'draft',
    owner_id uuid REFERENCES identity."user" (id),
    source text NOT NULL DEFAULT 'any',
    task_key text,
    block_after timestamptz,
    created_by uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    deprecated_at timestamptz,
    row_version bigint NOT NULL DEFAULT 1,
    CONSTRAINT event_definition_namespace_name_key UNIQUE (namespace, name),
    CONSTRAINT event_definition_namespace_check CHECK (char_length(namespace) BETWEEN 1 AND 100),
    CONSTRAINT event_definition_name_check
        CHECK (char_length(name) <= 64 AND name ~ '^[a-z][a-z0-9]*(_[a-z0-9]+)+$'),
    CONSTRAINT event_definition_description_check CHECK (char_length(description) <= 4000),
    CONSTRAINT event_definition_status_check
        CHECK (status IN ('draft', 'active', 'deprecated', 'blocked')),
    CONSTRAINT event_definition_source_check
        CHECK (source IN ('any', 'web', 'app', 'server', 'cli', 'import')),
    CONSTRAINT event_definition_task_key_check
        CHECK (task_key IS NULL OR task_key ~ '^T-[0-9]+$'),
    CONSTRAINT event_definition_row_version_check CHECK (row_version >= 1)
);

CREATE INDEX event_definition_owner_idx
    ON analytics.event_definition (owner_id) WHERE owner_id IS NOT NULL;

CREATE TABLE analytics.event_property (
    definition_id uuid NOT NULL REFERENCES analytics.event_definition (id) ON DELETE CASCADE,
    name text NOT NULL,
    position bigint NOT NULL,
    value_type text NOT NULL,
    required boolean NOT NULL DEFAULT false,
    allowed_values text[] NOT NULL DEFAULT '{}',
    pii_class text NOT NULL DEFAULT 'none',
    pii_rule text NOT NULL DEFAULT 'remove',
    description text NOT NULL DEFAULT '',
    PRIMARY KEY (definition_id, name),
    CONSTRAINT event_property_name_check CHECK (name ~ '^[a-z][a-z0-9_]{0,63}$'),
    CONSTRAINT event_property_value_type_check
        CHECK (value_type IN ('string', 'number', 'boolean', 'datetime', 'string[]')),
    CONSTRAINT event_property_allowed_values_check CHECK (cardinality(allowed_values) <= 100),
    CONSTRAINT event_property_pii_class_check
        CHECK (pii_class IN ('none', 'pseudonymous', 'pii')),
    CONSTRAINT event_property_pii_rule_check CHECK (pii_rule IN ('remove', 'hash')),
    CONSTRAINT event_property_description_check CHECK (char_length(description) <= 1000)
);

CREATE TABLE analytics.tracking_plan_version (
    namespace text NOT NULL,
    version bigint NOT NULL,
    strict boolean NOT NULL,
    change text NOT NULL,
    snapshot jsonb NOT NULL,
    created_by uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL,
    PRIMARY KEY (namespace, version),
    CONSTRAINT tracking_plan_version_version_check CHECK (version >= 1),
    CONSTRAINT tracking_plan_version_change_check CHECK (char_length(change) BETWEEN 1 AND 300)
);
