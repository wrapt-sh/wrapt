-- annotations: the change annotation registry (ADR-0069 §1, PA-FR-41, plan DT6 D2). One row per
-- release, experiment, flag, campaign, incident or data change that readouts and charts mark.
-- Automatic sources insert with ON CONFLICT (dedupe_key) DO NOTHING, so every source is
-- idempotent. `source_entity_id` is the source task's graph id: reads pass it through the graph's
-- visibility filter. Archiving is the only change to a row (a wrong manual entry would otherwise
-- mark every overlapping readout confounded for good).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.annotation (
    id uuid PRIMARY KEY,
    namespace text,
    kind text NOT NULL,
    at timestamptz NOT NULL,
    ends_at timestamptz,
    scope jsonb NOT NULL DEFAULT '{"properties": [], "events": [], "paths": []}',
    ref text,
    label text NOT NULL,
    source text NOT NULL,
    origin text NOT NULL,
    dedupe_key text,
    source_entity_id uuid,
    created_by uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL,
    archived_at timestamptz,
    CONSTRAINT annotation_dedupe_key_key UNIQUE (dedupe_key),
    CONSTRAINT annotation_kind_check
        CHECK (kind IN ('release', 'experiment', 'flag', 'campaign', 'incident', 'data')),
    CONSTRAINT annotation_source_check CHECK (source IN ('auto', 'manual')),
    CONSTRAINT annotation_origin_check
        CHECK (origin IN ('app_version', 'task', 'campaign', 'manual')),
    CONSTRAINT annotation_namespace_check
        CHECK (namespace IS NULL OR char_length(namespace) BETWEEN 1 AND 100),
    CONSTRAINT annotation_label_check CHECK (char_length(label) BETWEEN 1 AND 200),
    CONSTRAINT annotation_ref_check CHECK (ref IS NULL OR char_length(ref) BETWEEN 1 AND 300),
    CONSTRAINT annotation_ends_at_check CHECK (ends_at IS NULL OR ends_at > at),
    CONSTRAINT annotation_scope_check CHECK (
        jsonb_typeof(scope) = 'object'
        AND jsonb_typeof(scope -> 'properties') = 'array'
        AND jsonb_typeof(scope -> 'events') = 'array'
        AND jsonb_typeof(scope -> 'paths') = 'array'
        AND jsonb_array_length(scope -> 'properties') <= 20
        AND jsonb_array_length(scope -> 'events') <= 20
        AND jsonb_array_length(scope -> 'paths') <= 20
    ),
    -- Automatic annotations have no creator; manual ones always do.
    CONSTRAINT annotation_creator_check CHECK (
        (source = 'auto' AND created_by IS NULL) OR (source = 'manual' AND created_by IS NOT NULL)
    ),
    CONSTRAINT annotation_manual_origin_check CHECK (source = 'auto' OR origin = 'manual')
);

CREATE INDEX annotation_at_idx ON analytics.annotation (at, id);
CREATE INDEX annotation_namespace_at_idx ON analytics.annotation (namespace, at);
CREATE INDEX annotation_ref_idx ON analytics.annotation (ref) WHERE ref IS NOT NULL;
