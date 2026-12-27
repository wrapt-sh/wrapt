-- metric_catalog: the DT4 metric catalog (ADR-0065, plan DT4 D4). `analytics.metric` is the
-- catalog row (its `id` is the graph entity id of the `MET-n` key, as in Tasks, without a foreign key), `metric_version` holds the
-- immutable definitions (the service only inserts and selects them; there are no triggers, see
-- the module author guide) and `metric_certification` records who approved which version.
-- Enums are text plus CHECK.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.metric (
    id uuid PRIMARY KEY,
    key text NOT NULL UNIQUE CHECK (key ~ '^MET-[0-9]+$'),
    namespace text NOT NULL CHECK (char_length(namespace) BETWEEN 1 AND 100),
    slug text NOT NULL CHECK (slug ~ '^[a-z][a-z0-9_]{1,63}$'),
    source text NOT NULL,
    name text NOT NULL,
    description text NOT NULL DEFAULT '',
    format text NOT NULL DEFAULT 'number',
    direction text NOT NULL DEFAULT 'increase',
    owner_id uuid REFERENCES identity."user" (id),
    tags text[] NOT NULL DEFAULT '{}',
    status text NOT NULL DEFAULT 'draft',
    -- squawk-ignore prefer-bigint-over-int
    current_version integer NOT NULL DEFAULT 1,
    -- squawk-ignore prefer-bigint-over-int
    certified_version integer,
    -- Fields precomputed for certified series (DT4b, plan D19).
    precompute_segments text[] NOT NULL DEFAULT '{}',
    created_by uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    deprecated_at timestamptz,
    row_version bigint NOT NULL DEFAULT 1,
    CONSTRAINT metric_namespace_slug_key UNIQUE (namespace, slug),
    CONSTRAINT metric_source_check CHECK (source IN ('product', 'web', 'revenue')),
    CONSTRAINT metric_status_check CHECK (status IN ('draft', 'certified', 'deprecated')),
    CONSTRAINT metric_format_check CHECK (format IN ('number', 'percent', 'currency', 'duration')),
    CONSTRAINT metric_direction_check CHECK (direction IN ('increase', 'decrease')),
    CONSTRAINT metric_name_check CHECK (char_length(name) BETWEEN 1 AND 200),
    CONSTRAINT metric_description_check CHECK (char_length(description) <= 4000),
    CONSTRAINT metric_tags_check CHECK (cardinality(tags) <= 20),
    CONSTRAINT metric_precompute_segments_check CHECK (cardinality(precompute_segments) <= 20),
    CONSTRAINT metric_current_version_check CHECK (current_version >= 1),
    CONSTRAINT metric_certified_version_check
        CHECK (certified_version IS NULL OR certified_version BETWEEN 1 AND current_version),
    CONSTRAINT metric_row_version_check CHECK (row_version >= 1)
);

CREATE INDEX metric_status_idx ON analytics.metric (status, updated_at DESC);
CREATE INDEX metric_owner_idx ON analytics.metric (owner_id) WHERE owner_id IS NOT NULL;

-- One row per version; never updated or deleted by the service.
CREATE TABLE analytics.metric_version (
    metric_id uuid NOT NULL REFERENCES analytics.metric (id),
    -- squawk-ignore prefer-bigint-over-int
    version integer NOT NULL CHECK (version >= 1),
    spec jsonb NOT NULL,
    computation_hash bytea NOT NULL CHECK (octet_length(computation_hash) = 32),
    created_by uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL,
    PRIMARY KEY (metric_id, version)
);

-- Approvals of a version: the owner's and a certifier's (plan D5, D6).
CREATE TABLE analytics.metric_certification (
    metric_id uuid NOT NULL,
    -- squawk-ignore prefer-bigint-over-int
    version integer NOT NULL,
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    role text NOT NULL CHECK (role IN ('owner', 'certifier')),
    at timestamptz NOT NULL,
    PRIMARY KEY (metric_id, version, user_id),
    FOREIGN KEY (metric_id, version) REFERENCES analytics.metric_version (metric_id, version)
);
