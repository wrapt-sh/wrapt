-- The tables of Tasks, as one clean start. Wrapt runs this file in the plugin's own schema, as a role
-- that may touch nothing else.
--
-- The module in the server has the same tables from its own migrations, and the test
-- `the_package_has_the_tables_of_the_module` compares the two. So a change of a table goes into both:
-- a migration of the module and a new file here.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE tasks.apply_ledger (
    proposal_id uuid NOT NULL,
    operation text NOT NULL,
    fenced_through bigint DEFAULT 0 NOT NULL,
    result jsonb
);

CREATE TABLE tasks.code_link (
    id uuid NOT NULL,
    task_id uuid NOT NULL,
    provider text DEFAULT 'github'::text NOT NULL,
    repo_id bigint NOT NULL,
    repo_full_name text NOT NULL,
    kind text NOT NULL,
    -- The number of an issue or a pull request on GitHub, as in the module's table.
    -- squawk-ignore prefer-bigint-over-int
    number integer,
    branch text,
    url text NOT NULL,
    title text,
    state text NOT NULL,
    closing boolean NOT NULL,
    source text NOT NULL,
    author_login text,
    merged_at timestamp with time zone,
    base_ref text,
    provider_updated_at timestamp with time zone,
    explicit boolean DEFAULT false NOT NULL,
    removed_at timestamp with time zone,
    removed_reason text,
    attention boolean DEFAULT false NOT NULL,
    generation bigint DEFAULT 0 NOT NULL,
    created_at timestamp with time zone NOT NULL,
    updated_at timestamp with time zone NOT NULL,
    CONSTRAINT code_link_branch_check CHECK (((kind <> 'branch'::text) OR (branch IS NOT NULL))),
    CONSTRAINT code_link_kind_check CHECK ((kind = ANY (ARRAY['branch'::text, 'pr'::text, 'commit'::text]))),
    CONSTRAINT code_link_pr_number_check CHECK (((kind = 'pr'::text) = (number IS NOT NULL))),
    CONSTRAINT code_link_provider_check CHECK ((provider = 'github'::text)),
    CONSTRAINT code_link_removed_reason_check CHECK ((removed_reason = ANY (ARRAY['unlinked'::text, 'key_removed'::text]))),
    CONSTRAINT code_link_source_check CHECK ((source = ANY (ARRAY['branch_name'::text, 'title'::text, 'body'::text, 'api'::text, 'thread'::text]))),
    CONSTRAINT code_link_state_check CHECK ((state = ANY (ARRAY['active'::text, 'deleted'::text, 'draft'::text, 'open'::text, 'merged'::text, 'closed'::text]))),
    CONSTRAINT code_link_tombstone_check CHECK (((removed_at IS NULL) = (removed_reason IS NULL)))
)
WITH (autovacuum_vacuum_scale_factor='0.05', autovacuum_analyze_scale_factor='0.05');

CREATE TABLE tasks.custom_field_def (
    id uuid NOT NULL,
    entity_type text NOT NULL,
    key text NOT NULL,
    label text NOT NULL,
    type text NOT NULL,
    options jsonb DEFAULT '{}'::jsonb NOT NULL,
    required boolean DEFAULT false NOT NULL,
    "position" bigint NOT NULL,
    archived_at timestamp with time zone,
    project_id uuid NOT NULL
);

CREATE TABLE tasks.demo_record (
    slug text NOT NULL,
    entity_key text NOT NULL,
    kind text NOT NULL,
    version bigint NOT NULL,
    doc_seq bigint,
    created_at timestamp with time zone NOT NULL
);

CREATE TABLE tasks.description_history (
    task_id uuid NOT NULL,
    rev bigint NOT NULL,
    markdown text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE tasks.directory_merged_state (
    name text NOT NULL,
    after_at timestamp with time zone,
    after_id uuid,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE tasks.favourite (
    task_id uuid NOT NULL,
    user_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE tasks.label (
    id uuid NOT NULL,
    name text NOT NULL,
    color text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    created_by uuid NOT NULL,
    archived_at timestamp with time zone,
    project_id uuid NOT NULL
);

CREATE TABLE tasks.merge_move (
    merge_record_id uuid NOT NULL,
    task_id uuid NOT NULL,
    field text NOT NULL,
    task_key text NOT NULL,
    before_value text NOT NULL,
    after_value text NOT NULL,
    task_version bigint,
    at timestamp with time zone DEFAULT now() NOT NULL,
    undone_at timestamp with time zone,
    undo_outcome text
);

CREATE TABLE tasks.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamp with time zone DEFAULT now() NOT NULL
)
WITH (autovacuum_vacuum_scale_factor='0.02', autovacuum_vacuum_insert_scale_factor='0.05', autovacuum_analyze_scale_factor='0.1');

CREATE TABLE tasks.purge_fence (
    id boolean DEFAULT true NOT NULL,
    purging_since timestamp with time zone,
    CONSTRAINT purge_fence_id_check CHECK (id)
);

CREATE TABLE tasks.relation (
    id uuid NOT NULL,
    kind text NOT NULL,
    from_id uuid NOT NULL,
    to_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    created_by uuid NOT NULL,
    CONSTRAINT relation_check CHECK ((from_id <> to_id)),
    CONSTRAINT relation_kind_check CHECK ((kind = ANY (ARRAY['blocks'::text, 'duplicate_of'::text, 'relates_to'::text])))
);

CREATE TABLE tasks.subscription (
    task_id uuid NOT NULL,
    user_id uuid NOT NULL,
    reason text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE tasks.task (
    id uuid NOT NULL,
    number bigint NOT NULL,
    version bigint DEFAULT 1 NOT NULL,
    visibility text DEFAULT 'org'::text NOT NULL,
    acl_principals uuid[] DEFAULT '{}'::uuid[] NOT NULL,
    data_class text,
    custom jsonb DEFAULT '{}'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    created_by uuid NOT NULL,
    updated_by uuid NOT NULL,
    created_via jsonb NOT NULL,
    updated_via jsonb NOT NULL,
    archived_at timestamp with time zone,
    deleted_at timestamp with time zone,
    type_key text NOT NULL,
    title text NOT NULL,
    description_md text DEFAULT ''::text NOT NULL,
    description_rev bigint DEFAULT 0 NOT NULL,
    status text DEFAULT 'todo'::text NOT NULL,
    priority bigint DEFAULT 0 NOT NULL,
    assignee_id uuid,
    parent_id uuid,
    rank text NOT NULL COLLATE pg_catalog."C",
    due_date date,
    source_ref text,
    source_anchor text,
    source_meta jsonb,
    source_excerpt text,
    origin_channel text NOT NULL,
    ai_provenance jsonb,
    idempotency_key text,
    suggestion jsonb,
    started_at timestamp with time zone,
    completed_at timestamp with time zone,
    canceled_at timestamp with time zone,
    cancel_reason text,
    due_soon_notified_for date,
    overdue_notified_for date,
    platform_project_id uuid NOT NULL,
    CONSTRAINT task_cancel_reason_check CHECK ((cancel_reason = ANY (ARRAY['wont_do'::text, 'duplicate'::text, 'obsolete'::text, 'dismissed'::text, 'superseded'::text, 'stale'::text]))),
    CONSTRAINT task_cancel_reason_presence_check CHECK (((status = 'canceled'::text) = (cancel_reason IS NOT NULL))),
    CONSTRAINT task_completed_at_check CHECK (((status <> 'done'::text) OR (completed_at IS NOT NULL))),
    CONSTRAINT task_custom_check CHECK ((octet_length((custom)::text) <= 16384)),
    CONSTRAINT task_description_md_check CHECK ((octet_length(description_md) <= 102400)),
    CONSTRAINT task_origin_channel_check CHECK ((origin_channel = ANY (ARRAY['ui'::text, 'api'::text, 'mcp'::text, 'cli'::text, 'integration'::text, 'import'::text]))),
    CONSTRAINT task_priority_check CHECK (((priority >= 0) AND (priority <= 4))),
    CONSTRAINT task_source_excerpt_check CHECK ((char_length(source_excerpt) <= 500)),
    CONSTRAINT task_status_check CHECK ((status = ANY (ARRAY['suggested'::text, 'backlog'::text, 'todo'::text, 'in_progress'::text, 'in_review'::text, 'done'::text, 'canceled'::text]))),
    CONSTRAINT task_title_check CHECK (((char_length(title) >= 1) AND (char_length(title) <= 255))),
    CONSTRAINT task_visibility_check CHECK ((visibility = ANY (ARRAY['org'::text, 'restricted'::text])))
)
WITH (fillfactor='85', autovacuum_vacuum_scale_factor='0.02');

CREATE TABLE tasks.task_label (
    task_id uuid NOT NULL,
    label_id uuid NOT NULL
);

CREATE TABLE tasks.task_type (
    key text NOT NULL,
    label text NOT NULL,
    color text NOT NULL,
    icon text NOT NULL,
    template_md text DEFAULT ''::text NOT NULL,
    "position" bigint NOT NULL,
    archived_at timestamp with time zone,
    project_id uuid NOT NULL
);

CREATE TABLE tasks.tool_request (
    actor_key text NOT NULL,
    idempotency_key text NOT NULL,
    tool text NOT NULL,
    request_hash text NOT NULL,
    result jsonb NOT NULL,
    created_at timestamp with time zone NOT NULL
)
WITH (fillfactor='70', autovacuum_vacuum_scale_factor='0.01', autovacuum_vacuum_threshold='100');

CREATE TABLE tasks.type_field (
    type_key text NOT NULL,
    field_key text NOT NULL,
    "position" bigint NOT NULL,
    rule jsonb DEFAULT '{}'::jsonb NOT NULL,
    project_id uuid NOT NULL
);

ALTER TABLE tasks.apply_ledger
    ADD CONSTRAINT apply_ledger_pkey PRIMARY KEY (proposal_id, operation);
ALTER TABLE tasks.code_link
    ADD CONSTRAINT code_link_pkey PRIMARY KEY (id);
ALTER TABLE tasks.custom_field_def
    ADD CONSTRAINT custom_field_def_pkey PRIMARY KEY (id);
ALTER TABLE tasks.demo_record
    ADD CONSTRAINT demo_record_pkey PRIMARY KEY (slug);
ALTER TABLE tasks.description_history
    ADD CONSTRAINT description_history_pkey PRIMARY KEY (task_id, rev);
ALTER TABLE tasks.directory_merged_state
    ADD CONSTRAINT directory_merged_state_pkey PRIMARY KEY (name);
ALTER TABLE tasks.favourite
    ADD CONSTRAINT favourite_pkey PRIMARY KEY (task_id, user_id);
ALTER TABLE tasks.label
    ADD CONSTRAINT label_pkey PRIMARY KEY (id);
ALTER TABLE tasks.merge_move
    ADD CONSTRAINT merge_move_pkey PRIMARY KEY (merge_record_id, task_id, field);
ALTER TABLE tasks.processed_event
    ADD CONSTRAINT processed_event_pkey PRIMARY KEY (consumer, event_id);
ALTER TABLE tasks.purge_fence
    ADD CONSTRAINT purge_fence_pkey PRIMARY KEY (id);
ALTER TABLE tasks.relation
    ADD CONSTRAINT relation_kind_from_id_to_id_key UNIQUE (kind, from_id, to_id);
ALTER TABLE tasks.relation
    ADD CONSTRAINT relation_pkey PRIMARY KEY (id);
ALTER TABLE tasks.subscription
    ADD CONSTRAINT subscription_pkey PRIMARY KEY (task_id, user_id);
ALTER TABLE tasks.task
    ADD CONSTRAINT task_idempotency_key_key UNIQUE (idempotency_key);
ALTER TABLE tasks.task_label
    ADD CONSTRAINT task_label_pkey PRIMARY KEY (task_id, label_id);
ALTER TABLE tasks.task
    ADD CONSTRAINT task_number_key UNIQUE (number);
ALTER TABLE tasks.task
    ADD CONSTRAINT task_pkey PRIMARY KEY (id);
ALTER TABLE tasks.task_type
    ADD CONSTRAINT task_type_project_key PRIMARY KEY (project_id, key);
ALTER TABLE tasks.tool_request
    ADD CONSTRAINT tool_request_pkey PRIMARY KEY (actor_key, idempotency_key);
ALTER TABLE tasks.type_field
    ADD CONSTRAINT type_field_project_key PRIMARY KEY (project_id, type_key, field_key);

CREATE UNIQUE INDEX code_link_branch_key ON tasks.code_link USING btree (task_id, provider, repo_id, branch) WHERE (kind = 'branch'::text);
CREATE INDEX code_link_branch_lookup ON tasks.code_link USING btree (provider, repo_id, branch) WHERE (kind = 'branch'::text);
CREATE UNIQUE INDEX code_link_pr_key ON tasks.code_link USING btree (task_id, provider, repo_id, number) WHERE (kind = 'pr'::text);
CREATE INDEX code_link_pr_lookup ON tasks.code_link USING btree (provider, repo_id, number) WHERE (kind = 'pr'::text);
CREATE INDEX code_link_task ON tasks.code_link USING btree (task_id) WHERE (removed_at IS NULL);
CREATE INDEX custom_field_def_project_idx ON tasks.custom_field_def USING btree (project_id);
CREATE UNIQUE INDEX custom_field_def_project_key ON tasks.custom_field_def USING btree (project_id, entity_type, key);
CREATE INDEX favourite_user ON tasks.favourite USING btree (user_id);
CREATE UNIQUE INDEX label_project_name ON tasks.label USING btree (project_id, lower(name));
CREATE INDEX merge_move_at ON tasks.merge_move USING btree (at);
CREATE INDEX merge_move_task ON tasks.merge_move USING btree (task_id);
CREATE INDEX processed_event_at_idx ON tasks.processed_event USING btree (processed_at);
CREATE INDEX relation_from_kind_idx ON tasks.relation USING btree (from_id, kind);
CREATE INDEX relation_to_kind ON tasks.relation USING btree (to_id, kind);
CREATE INDEX subscription_user ON tasks.subscription USING btree (user_id);
CREATE INDEX task_acl ON tasks.task USING gin (acl_principals);
CREATE INDEX task_agent_ref_created_idx ON tasks.task USING btree ((((created_via -> 'agent'::text) ->> 'ref'::text)), created_at);
CREATE INDEX task_assignee ON tasks.task USING btree (assignee_id, status) WHERE (deleted_at IS NULL);
CREATE INDEX task_closed ON tasks.task USING btree (status, completed_at DESC) WHERE (deleted_at IS NULL);
CREATE INDEX task_custom ON tasks.task USING gin (custom jsonb_path_ops);
CREATE INDEX task_deleted ON tasks.task USING btree (deleted_at) WHERE (deleted_at IS NOT NULL);
CREATE INDEX task_description_trgm ON tasks.task USING gin (description_md public.gin_trgm_ops);
CREATE INDEX task_due_idx ON tasks.task USING btree (due_date, id) WHERE ((deleted_at IS NULL) AND (due_date IS NOT NULL));
CREATE INDEX task_label_label ON tasks.task_label USING btree (label_id);
CREATE INDEX task_live_status_rank_idx ON tasks.task USING btree (status, rank) WHERE ((archived_at IS NULL) AND (deleted_at IS NULL));
CREATE INDEX task_parent ON tasks.task USING btree (parent_id) WHERE ((parent_id IS NOT NULL) AND (deleted_at IS NULL));
CREATE INDEX task_platform_project_idx ON tasks.task USING btree (platform_project_id);
CREATE INDEX task_project_status_priority_rank ON tasks.task USING btree (platform_project_id, status, priority, rank) WHERE ((archived_at IS NULL) AND (deleted_at IS NULL));
CREATE UNIQUE INDEX task_project_status_rank ON tasks.task USING btree (platform_project_id, status, rank) WHERE ((archived_at IS NULL) AND (deleted_at IS NULL));
CREATE INDEX task_query_order ON tasks.task USING btree ((
CASE priority
    WHEN 0 THEN (5)::bigint
    ELSE priority
END), rank, id) WHERE (deleted_at IS NULL);
CREATE INDEX task_status_priority_rank ON tasks.task USING btree (status, priority, rank) WHERE ((archived_at IS NULL) AND (deleted_at IS NULL));
CREATE INDEX task_suggested ON tasks.task USING btree (created_at) WHERE (status = 'suggested'::text);
CREATE INDEX task_title_trgm ON tasks.task USING gin (title public.gin_trgm_ops);
CREATE INDEX task_type_project_idx ON tasks.task_type USING btree (project_id);
CREATE INDEX tool_request_created_at ON tasks.tool_request USING btree (created_at);

ALTER TABLE tasks.code_link
    ADD CONSTRAINT code_link_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks.task(id);
ALTER TABLE tasks.custom_field_def
    ADD CONSTRAINT custom_field_def_project_fk FOREIGN KEY (project_id) REFERENCES projects.project(id);
ALTER TABLE tasks.description_history
    ADD CONSTRAINT description_history_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks.task(id);
ALTER TABLE tasks.favourite
    ADD CONSTRAINT favourite_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks.task(id);
ALTER TABLE tasks.favourite
    ADD CONSTRAINT favourite_user_id_fkey FOREIGN KEY (user_id) REFERENCES identity."user"(id);
ALTER TABLE tasks.label
    ADD CONSTRAINT label_created_by_fkey FOREIGN KEY (created_by) REFERENCES identity."user"(id);
ALTER TABLE tasks.label
    ADD CONSTRAINT label_project_fk FOREIGN KEY (project_id) REFERENCES projects.project(id);
ALTER TABLE tasks.relation
    ADD CONSTRAINT relation_created_by_fkey FOREIGN KEY (created_by) REFERENCES identity."user"(id);
ALTER TABLE tasks.relation
    ADD CONSTRAINT relation_from_id_fkey FOREIGN KEY (from_id) REFERENCES tasks.task(id);
ALTER TABLE tasks.relation
    ADD CONSTRAINT relation_to_id_fkey FOREIGN KEY (to_id) REFERENCES tasks.task(id);
ALTER TABLE tasks.subscription
    ADD CONSTRAINT subscription_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks.task(id);
ALTER TABLE tasks.subscription
    ADD CONSTRAINT subscription_user_id_fkey FOREIGN KEY (user_id) REFERENCES identity."user"(id);
ALTER TABLE tasks.task
    ADD CONSTRAINT task_assignee_id_fkey FOREIGN KEY (assignee_id) REFERENCES identity."user"(id);
ALTER TABLE tasks.task
    ADD CONSTRAINT task_created_by_fkey FOREIGN KEY (created_by) REFERENCES identity."user"(id);
ALTER TABLE tasks.task_label
    ADD CONSTRAINT task_label_label_id_fkey FOREIGN KEY (label_id) REFERENCES tasks.label(id);
ALTER TABLE tasks.task_label
    ADD CONSTRAINT task_label_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks.task(id);
ALTER TABLE tasks.task
    ADD CONSTRAINT task_parent_id_fkey FOREIGN KEY (parent_id) REFERENCES tasks.task(id);
ALTER TABLE tasks.task
    ADD CONSTRAINT task_platform_project_fk FOREIGN KEY (platform_project_id) REFERENCES projects.project(id);
ALTER TABLE tasks.task
    ADD CONSTRAINT task_type_key_project_fk FOREIGN KEY (platform_project_id, type_key) REFERENCES tasks.task_type(project_id, key);
ALTER TABLE tasks.task_type
    ADD CONSTRAINT task_type_project_fk FOREIGN KEY (project_id) REFERENCES projects.project(id);
ALTER TABLE tasks.task
    ADD CONSTRAINT task_updated_by_fkey FOREIGN KEY (updated_by) REFERENCES identity."user"(id);
ALTER TABLE tasks.type_field
    ADD CONSTRAINT type_field_type_project_fk FOREIGN KEY (project_id, type_key) REFERENCES tasks.task_type(project_id, key);

-- Work that writes reads this row first. In the server a purge sets it; the purge of an installed
-- plugin drops the whole schema.
INSERT INTO tasks.purge_fence (id) VALUES (true);
