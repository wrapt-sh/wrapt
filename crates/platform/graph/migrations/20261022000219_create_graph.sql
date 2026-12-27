-- create_graph: the link graph schema of ADR-0008 (entities, aliases, link kinds, links, user mentions, child counters).
-- Qualify every object with the crate's schema (graph.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE graph.prefix (
    prefix text PRIMARY KEY CHECK (prefix ~ '^[A-Z]{1,4}$'),
    module text NOT NULL,
    entity_type text NOT NULL,
    autodetect boolean NOT NULL,
    children text[] NOT NULL DEFAULT '{}'
);

CREATE TABLE graph.entity (
    id uuid PRIMARY KEY,
    prefix text REFERENCES graph.prefix (prefix),
    number bigint,
    external_key text UNIQUE,
    parent_id uuid REFERENCES graph.entity (id),
    child_kind text,
    child_number bigint,
    module text NOT NULL,
    entity_type text NOT NULL,
    title text NOT NULL,
    chip_state text,
    visibility text NOT NULL CHECK (visibility IN ('org', 'restricted')),
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_class text,
    state text NOT NULL DEFAULT 'active'
        CHECK (state IN ('active', 'archived', 'deleted', 'merged', 'erased', 'purged')),
    merged_into uuid REFERENCES graph.entity (id),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (prefix, number),
    UNIQUE (parent_id, child_kind, child_number),
    CHECK ((state = 'merged') = (merged_into IS NOT NULL)),
    CHECK (merged_into <> id),
    CHECK (
        -- keyed
        (external_key IS NULL AND prefix IS NOT NULL AND number IS NOT NULL
            AND parent_id IS NULL AND child_kind IS NULL AND child_number IS NULL)
        -- child (carries its parent's prefix)
        OR (external_key IS NULL AND prefix IS NOT NULL AND number IS NULL
            AND parent_id IS NOT NULL AND child_kind IS NOT NULL AND child_number IS NOT NULL)
        -- external
        OR (external_key IS NOT NULL AND prefix IS NULL AND number IS NULL
            AND parent_id IS NULL AND child_kind IS NULL AND child_number IS NULL)
    )
);

CREATE INDEX entity_merged_into_idx ON graph.entity (merged_into) WHERE merged_into IS NOT NULL;

CREATE TABLE graph.alias (
    alias text PRIMARY KEY,
    entity_id uuid NOT NULL REFERENCES graph.entity (id),
    reason text NOT NULL CHECK (reason IN ('merged', 'imported', 'slug')),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX alias_entity_idx ON graph.alias (entity_id);

CREATE TABLE graph.link_kind (
    kind text PRIMARY KEY,
    label text NOT NULL,
    inverse_label text NOT NULL,
    "symmetric" boolean NOT NULL,
    owner_module text NOT NULL,
    allowed_from text[],
    allowed_to text[]
);

CREATE TABLE graph.link (
    id uuid PRIMARY KEY,
    from_id uuid NOT NULL REFERENCES graph.entity (id),
    to_id uuid NOT NULL REFERENCES graph.entity (id),
    kind text NOT NULL REFERENCES graph.link_kind (kind),
    source text NOT NULL,
    anchor jsonb,
    anchor_key text NOT NULL DEFAULT '',
    created_by uuid NOT NULL,
    created_via jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (from_id, to_id, kind, source, anchor_key),
    CHECK (from_id <> to_id)
);

-- Covering indexes: backlinks, outlinks and the `linked_to` probe read the other endpoint from the
-- index alone (index-only scans; ADR-0008, plan T15).
CREATE INDEX link_to_idx ON graph.link (to_id, kind) INCLUDE (from_id);
CREATE INDEX link_from_idx ON graph.link (from_id, kind) INCLUDE (to_id);

CREATE TABLE graph.user_mention (
    entity_id uuid NOT NULL REFERENCES graph.entity (id),
    user_id uuid NOT NULL,
    field text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (entity_id, user_id, field)
);

CREATE TABLE graph.child_counter (
    parent_id uuid NOT NULL REFERENCES graph.entity (id),
    child_kind text NOT NULL,
    next bigint NOT NULL,
    PRIMARY KEY (parent_id, child_kind)
);
