-- create_directory: the Directory plugin's tables (ADR-0126 section 3, plan DR3 task 2). The
-- Directory holds people, organizations and accounts, the identifiers and relations that tie
-- them together, and for each identifier and relation the plugins that assert it. Expand only:
-- a new schema, nothing older touches it (ADR-0003, N-1). Foreign keys stay inside `directory`
-- or point at `projects.project` and `identity."user"` (ADR-0003). Entity ids equal the graph
-- entity ids but carry no foreign key: the owning plugin's graph purge must not depend on this
-- schema's rows.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The Directory's own role owns the schema, which the migrate bootstrap creates.
CREATE TABLE directory.person (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    project_id uuid NOT NULL REFERENCES projects.project (id),
    version bigint NOT NULL DEFAULT 1,
    visibility text NOT NULL DEFAULT 'org' CHECK (visibility IN ('org', 'restricted')),
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_class text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    deleted_at timestamptz,
    display_name text CHECK (char_length(display_name) BETWEEN 1 AND 200),
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'merged', 'erased', 'trashed')),
    merged_into uuid REFERENCES directory.person (id) DEFERRABLE INITIALLY DEFERRED,
    sources text[] NOT NULL DEFAULT '{}',
    CONSTRAINT person_erased_check CHECK (status <> 'erased' OR display_name IS NULL)
);
CREATE INDEX person_project ON directory.person (project_id);
CREATE INDEX person_merged_into ON directory.person (merged_into) WHERE merged_into IS NOT NULL;

CREATE TABLE directory.organization (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    project_id uuid NOT NULL REFERENCES projects.project (id),
    version bigint NOT NULL DEFAULT 1,
    visibility text NOT NULL DEFAULT 'org' CHECK (visibility IN ('org', 'restricted')),
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_class text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    deleted_at timestamptz,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 200),
    website text,
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'hidden', 'merged', 'erased', 'trashed')),
    merged_into uuid REFERENCES directory.organization (id) DEFERRABLE INITIALLY DEFERRED,
    sources text[] NOT NULL DEFAULT '{}'
);
CREATE INDEX organization_project ON directory.organization (project_id);
CREATE INDEX organization_merged_into ON directory.organization (merged_into) WHERE merged_into IS NOT NULL;

-- `project_id` is NULL while the source (`crm.product_account`) has no project.
CREATE TABLE directory.account (
    id uuid PRIMARY KEY,
    project_id uuid REFERENCES projects.project (id),
    namespace text NOT NULL CHECK (char_length(namespace) BETWEEN 1 AND 100),
    external_key text NOT NULL UNIQUE,
    name text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    sources text[] NOT NULL DEFAULT '{}'
);

-- The owner row of an identifier value: one current owner per `(project_id, kind, value_norm)`.
CREATE TABLE directory.identifier (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES projects.project (id),
    kind text NOT NULL CHECK (char_length(kind) BETWEEN 1 AND 100),
    value_norm text NOT NULL CHECK (char_length(value_norm) BETWEEN 1 AND 500),
    match_key text,
    value_hmac bytea,
    entity_id uuid NOT NULL,
    is_primary boolean NOT NULL DEFAULT false,
    valid_from timestamptz NOT NULL DEFAULT now(),
    valid_to timestamptz
);
CREATE UNIQUE INDEX identifier_current_owner
    ON directory.identifier (project_id, kind, value_norm) WHERE valid_to IS NULL;
CREATE INDEX identifier_entity ON directory.identifier (entity_id) WHERE valid_to IS NULL;
CREATE INDEX identifier_match_key ON directory.identifier (project_id, match_key) WHERE match_key IS NOT NULL;

CREATE TABLE directory.identifier_assertion (
    id uuid PRIMARY KEY,
    identifier_id uuid NOT NULL REFERENCES directory.identifier (id) ON DELETE CASCADE,
    project_id uuid NOT NULL REFERENCES projects.project (id),
    source_plugin text NOT NULL CHECK (char_length(source_plugin) BETWEEN 1 AND 100),
    method text NOT NULL CHECK (char_length(method) BETWEEN 1 AND 100),
    confidence real CHECK (confidence BETWEEN 0 AND 1),
    evidence jsonb NOT NULL DEFAULT '{}' CHECK (octet_length(evidence::text) <= 16384),
    asserted_by uuid REFERENCES identity."user" (id),
    data_class text,
    valid_from timestamptz NOT NULL DEFAULT now(),
    valid_to timestamptz
);
CREATE UNIQUE INDEX identifier_assertion_current
    ON directory.identifier_assertion (identifier_id, source_plugin) WHERE valid_to IS NULL;
CREATE INDEX identifier_assertion_source ON directory.identifier_assertion (source_plugin) WHERE valid_to IS NULL;

CREATE TABLE directory.relation (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES projects.project (id),
    kind text NOT NULL CHECK (kind IN ('works_at', 'belongs_to', 'billed_as')),
    from_id uuid NOT NULL,
    to_id uuid NOT NULL,
    valid_from timestamptz NOT NULL DEFAULT now(),
    valid_to timestamptz
);
CREATE UNIQUE INDEX relation_current
    ON directory.relation (project_id, kind, from_id, to_id) WHERE valid_to IS NULL;
CREATE INDEX relation_from ON directory.relation (from_id) WHERE valid_to IS NULL;
CREATE INDEX relation_to ON directory.relation (to_id) WHERE valid_to IS NULL;

CREATE TABLE directory.relation_assertion (
    id uuid PRIMARY KEY,
    relation_id uuid NOT NULL REFERENCES directory.relation (id) ON DELETE CASCADE,
    project_id uuid NOT NULL REFERENCES projects.project (id),
    source_plugin text NOT NULL CHECK (char_length(source_plugin) BETWEEN 1 AND 100),
    method text NOT NULL CHECK (char_length(method) BETWEEN 1 AND 100),
    confidence real CHECK (confidence BETWEEN 0 AND 1),
    evidence jsonb NOT NULL DEFAULT '{}' CHECK (octet_length(evidence::text) <= 16384),
    asserted_by uuid REFERENCES identity."user" (id),
    data_class text,
    valid_from timestamptz NOT NULL DEFAULT now(),
    valid_to timestamptz
);
CREATE UNIQUE INDEX relation_assertion_current
    ON directory.relation_assertion (relation_id, source_plugin) WHERE valid_to IS NULL;
CREATE INDEX relation_assertion_source ON directory.relation_assertion (source_plugin) WHERE valid_to IS NULL;

-- An attribute key belongs to one plugin (`<plugin>.<field>`), so the assertion columns live here.
CREATE TABLE directory.attribute (
    entity_id uuid NOT NULL,
    key text NOT NULL CHECK (char_length(key) BETWEEN 1 AND 200),
    project_id uuid NOT NULL REFERENCES projects.project (id),
    value jsonb NOT NULL CHECK (octet_length(value::text) <= 16384),
    source_plugin text NOT NULL CHECK (char_length(source_plugin) BETWEEN 1 AND 100),
    method text NOT NULL CHECK (char_length(method) BETWEEN 1 AND 100),
    confidence real CHECK (confidence BETWEEN 0 AND 1),
    evidence jsonb NOT NULL DEFAULT '{}' CHECK (octet_length(evidence::text) <= 16384),
    asserted_by uuid REFERENCES identity."user" (id),
    data_class text,
    valid_from timestamptz NOT NULL DEFAULT now(),
    valid_to timestamptz,
    PRIMARY KEY (entity_id, key)
);

CREATE TABLE directory.merge_record (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES projects.project (id),
    entity text NOT NULL CHECK (entity IN ('organization', 'person')),
    from_id uuid NOT NULL,
    into_id uuid NOT NULL,
    snapshot jsonb NOT NULL,
    moved jsonb NOT NULL,
    choices jsonb NOT NULL,
    actor uuid NOT NULL REFERENCES identity."user" (id),
    at timestamptz NOT NULL DEFAULT now(),
    undo_until timestamptz
);
CREATE INDEX merge_record_from ON directory.merge_record (from_id);
CREATE INDEX merge_record_into ON directory.merge_record (into_id);

-- The resolver's automatic decisions (ADR-0082) and recorded identifier conflicts.
CREATE TABLE directory.decision (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES projects.project (id),
    subject_kind text NOT NULL,
    subject_key text NOT NULL,
    caller text NOT NULL,
    caller_ref text,
    result_ref text,
    rule text NOT NULL,
    at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX decision_subject ON directory.decision (project_id, subject_kind, subject_key, at DESC);

-- Normalisation rules (ADR-0082): workspace-wide while `project_id` is NULL.
CREATE TABLE directory.domain_rule (
    pattern text PRIMARY KEY,
    project_id uuid REFERENCES projects.project (id),
    kind text NOT NULL CHECK (kind IN ('free_mail', 'disposable', 'internal', 'ignored')),
    source text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid REFERENCES identity."user" (id)
);

CREATE TABLE directory.match_override (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES projects.project (id),
    subject_kind text NOT NULL,
    subject_key text NOT NULL,
    target_ref text,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (project_id, subject_kind, subject_key)
);

-- One row per declared creation source (ADR-0126 section 6).
CREATE TABLE directory.creation_source (
    id text PRIMARY KEY,
    project_id uuid REFERENCES projects.project (id),
    enabled boolean NOT NULL DEFAULT false,
    statement_version text,
    changed_by uuid REFERENCES identity."user" (id),
    changed_at timestamptz NOT NULL DEFAULT now()
);

-- The quiesce row of the plugin purge (ADR-0115): one row, `purging_since` set while it runs.
CREATE TABLE directory.purge_fence (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    purging_since timestamptz
);
INSERT INTO directory.purge_fence (id, purging_since) VALUES (true, NULL);

-- Progress of the copy from the CRM and of the drift checks: one row.
CREATE TABLE directory.sync_state (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    backfill_completed_at timestamptz,
    last_drift_at timestamptz,
    last_drift_full_at timestamptz,
    last_drift_count bigint
);
INSERT INTO directory.sync_state (id) VALUES (true);
