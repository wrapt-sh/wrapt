-- create_tasks: task workflow, typed fields, labels, relations and subscription/history storage.
-- Standard entity columns and live rank uniqueness follow ADR-0003 and WK1a D2/D5/D10.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE tasks.task_type (
    key text PRIMARY KEY,
    label text NOT NULL,
    color text NOT NULL,
    icon text NOT NULL,
    template_md text NOT NULL DEFAULT '',
    position bigint NOT NULL,
    archived_at timestamptz
);

CREATE TABLE tasks.custom_field_def (
    id uuid PRIMARY KEY,
    entity_type text NOT NULL,
    key text NOT NULL,
    label text NOT NULL,
    type text NOT NULL,
    options jsonb NOT NULL DEFAULT '{}',
    required boolean NOT NULL DEFAULT false,
    position bigint NOT NULL,
    archived_at timestamptz,
    UNIQUE (entity_type, key)
);

CREATE TABLE tasks.type_field (
    type_key text NOT NULL REFERENCES tasks.task_type (key),
    field_key text NOT NULL,
    position bigint NOT NULL,
    rule jsonb NOT NULL DEFAULT '{}',
    PRIMARY KEY (type_key, field_key)
);

CREATE TABLE tasks.task (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    version bigint NOT NULL DEFAULT 1,
    visibility text NOT NULL DEFAULT 'org' CHECK (visibility IN ('org', 'restricted')),
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_class text,
    custom jsonb NOT NULL DEFAULT '{}' CHECK (octet_length(custom::text) <= 16384),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    deleted_at timestamptz,
    type_key text NOT NULL REFERENCES tasks.task_type (key),
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 255),
    description_md text NOT NULL DEFAULT '' CHECK (octet_length(description_md) <= 102400),
    description_rev bigint NOT NULL DEFAULT 0,
    status text NOT NULL DEFAULT 'todo' CHECK (status IN
        ('suggested', 'backlog', 'todo', 'in_progress', 'in_review', 'done', 'canceled')),
    priority bigint NOT NULL DEFAULT 0 CHECK (priority BETWEEN 0 AND 4),
    assignee_id uuid REFERENCES identity."user" (id),
    parent_id uuid REFERENCES tasks.task (id),
    rank text COLLATE "C" NOT NULL,
    due_date date,
    source_ref text,
    source_anchor text,
    source_meta jsonb,
    source_excerpt text CHECK (char_length(source_excerpt) <= 500),
    origin_channel text NOT NULL CHECK (origin_channel IN ('ui', 'api', 'mcp', 'cli', 'integration', 'import')),
    ai_provenance jsonb,
    idempotency_key text UNIQUE,
    suggestion jsonb,
    started_at timestamptz,
    completed_at timestamptz,
    canceled_at timestamptz,
    cancel_reason text CHECK (cancel_reason IN ('wont_do', 'duplicate', 'obsolete', 'dismissed', 'superseded', 'stale')),
    due_soon_notified_for date,
    overdue_notified_for date,
    CONSTRAINT task_cancel_reason_presence_check CHECK ((status = 'canceled') = (cancel_reason IS NOT NULL)),
    CONSTRAINT task_completed_at_check CHECK (status <> 'done' OR completed_at IS NOT NULL)
);

CREATE UNIQUE INDEX task_live_status_rank ON tasks.task (status, rank) WHERE archived_at IS NULL AND deleted_at IS NULL;
CREATE INDEX task_closed ON tasks.task (status, completed_at DESC) WHERE deleted_at IS NULL;
CREATE INDEX task_assignee ON tasks.task (assignee_id, status) WHERE deleted_at IS NULL;
CREATE INDEX task_suggested ON tasks.task (created_at) WHERE status = 'suggested';
CREATE INDEX task_acl ON tasks.task USING gin (acl_principals);
CREATE INDEX task_title_trgm ON tasks.task USING gin (title public.gin_trgm_ops);
CREATE INDEX task_description_trgm ON tasks.task USING gin (description_md public.gin_trgm_ops);
CREATE INDEX task_status_priority_rank ON tasks.task (status, priority, rank) WHERE archived_at IS NULL AND deleted_at IS NULL;
CREATE INDEX task_custom ON tasks.task USING gin (custom jsonb_path_ops);
CREATE INDEX task_parent ON tasks.task (parent_id) WHERE parent_id IS NOT NULL AND deleted_at IS NULL;
CREATE INDEX task_deleted ON tasks.task (deleted_at) WHERE deleted_at IS NOT NULL;

-- query_order: the Tasks default keyset order, including archived views.
-- The analyzed-fixture EXPLAIN gate found sequential scans for the default,
-- my_created and archived views without an index matching priority_rank, rank, id.
CREATE INDEX task_query_order ON tasks.task (
    ((CASE priority WHEN 0 THEN 5 ELSE priority END)::bigint), rank, id
) WHERE deleted_at IS NULL;

CREATE TABLE tasks.label (
    id uuid PRIMARY KEY,
    name text NOT NULL,
    color text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    archived_at timestamptz
);
CREATE UNIQUE INDEX label_name ON tasks.label (lower(name));

CREATE TABLE tasks.task_label (
    task_id uuid NOT NULL REFERENCES tasks.task (id),
    label_id uuid NOT NULL REFERENCES tasks.label (id),
    PRIMARY KEY (task_id, label_id)
);
CREATE INDEX task_label_label ON tasks.task_label (label_id);

CREATE TABLE tasks.relation (
    id uuid PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('blocks', 'duplicate_of', 'relates_to')),
    from_id uuid NOT NULL REFERENCES tasks.task (id),
    to_id uuid NOT NULL REFERENCES tasks.task (id),
    created_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    UNIQUE (kind, from_id, to_id),
    CHECK (from_id <> to_id)
);
CREATE INDEX relation_to_kind ON tasks.relation (to_id, kind);

CREATE TABLE tasks.subscription (
    task_id uuid NOT NULL REFERENCES tasks.task (id),
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    reason text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (task_id, user_id)
);
CREATE INDEX subscription_user ON tasks.subscription (user_id);

CREATE TABLE tasks.description_history (
    task_id uuid NOT NULL REFERENCES tasks.task (id),
    rev bigint NOT NULL,
    markdown text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (task_id, rev)
);

CREATE TABLE tasks.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);
