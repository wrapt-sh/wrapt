-- The tables of Boards, as one clean start. Wrapt runs this file in the plugin's own schema, as a
-- role that may touch nothing else.
--
-- The module in the server has the same tables from its own migrations, and the test
-- `the_package_has_the_tables_of_the_module` compares the two. So a change of a table goes into both:
-- a migration of the module and a new file here.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE boards.agent_edit (
    id uuid NOT NULL,
    board_id uuid NOT NULL,
    actor jsonb NOT NULL,
    ops jsonb NOT NULL,
    before jsonb NOT NULL,
    created_at timestamp with time zone NOT NULL,
    source_ref text DEFAULT ''::text NOT NULL,
    proposal_id uuid,
    idempotency_key text,
    after_hashes jsonb DEFAULT '{}'::jsonb NOT NULL,
    inserted text[] DEFAULT '{}'::text[] NOT NULL,
    doc_seq_before bigint DEFAULT 0 NOT NULL,
    doc_seq_after bigint DEFAULT 0 NOT NULL,
    summary jsonb DEFAULT '{}'::jsonb NOT NULL,
    reverted_at timestamp with time zone,
    reverted_by uuid
);

CREATE TABLE boards.apply_ledger (
    proposal_id uuid NOT NULL,
    operation text NOT NULL,
    fenced_through bigint DEFAULT 0 NOT NULL,
    result jsonb,
    board_id uuid
);

CREATE TABLE boards.board (
    id uuid NOT NULL,
    number bigint NOT NULL,
    version bigint DEFAULT 1 NOT NULL,
    title text NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    owner_id uuid NOT NULL,
    visibility text DEFAULT 'org'::text NOT NULL,
    acl_principals uuid[] DEFAULT '{}'::uuid[] NOT NULL,
    data_class text,
    org_role text DEFAULT 'editor'::text NOT NULL,
    agent_policy text DEFAULT 'direct'::text NOT NULL,
    is_template boolean DEFAULT false NOT NULL,
    template_scope text,
    template_category text,
    source jsonb,
    thumbnail_file_id uuid,
    -- As in the module's table.
    -- squawk-ignore prefer-bigint-over-int
    item_count integer DEFAULT 0 NOT NULL,
    doc_seq bigint DEFAULT 0 NOT NULL,
    starred_by uuid[] DEFAULT '{}'::uuid[] NOT NULL,
    last_opened jsonb DEFAULT '{}'::jsonb NOT NULL,
    created_at timestamp with time zone NOT NULL,
    created_by uuid NOT NULL,
    created_via jsonb NOT NULL,
    updated_at timestamp with time zone NOT NULL,
    updated_by uuid NOT NULL,
    updated_via jsonb NOT NULL,
    archived_at timestamp with time zone,
    deleted_at timestamp with time zone,
    deleted_by uuid,
    projected_seq bigint DEFAULT 0 NOT NULL,
    folder_id uuid,
    template_kind text DEFAULT 'board'::text NOT NULL,
    project_id uuid NOT NULL,
    purge_claim uuid,
    purge_claim_until timestamp with time zone,
    CONSTRAINT board_agent_policy_check CHECK ((agent_policy = ANY (ARRAY['direct'::text, 'review'::text, 'read_only'::text]))),
    CONSTRAINT board_deleted_by_check CHECK (((deleted_by IS NULL) OR (deleted_at IS NOT NULL))),
    CONSTRAINT board_description_check CHECK ((char_length(description) <= 10000)),
    CONSTRAINT board_item_count_check CHECK ((item_count >= 0)),
    CONSTRAINT board_org_role_check CHECK ((org_role = ANY (ARRAY['viewer'::text, 'commenter'::text, 'editor'::text]))),
    CONSTRAINT board_template_category_check CHECK ((char_length(template_category) <= 64)),
    CONSTRAINT board_template_check CHECK ((is_template OR ((template_scope IS NULL) AND (template_category IS NULL)))),
    CONSTRAINT board_template_kind_check CHECK ((template_kind = ANY (ARRAY['board'::text, 'frame'::text]))),
    CONSTRAINT board_template_scope_check CHECK ((char_length(template_scope) <= 64)),
    CONSTRAINT board_title_check CHECK (((char_length(title) >= 1) AND (char_length(title) <= 255))),
    CONSTRAINT board_visibility_check CHECK ((visibility = ANY (ARRAY['org'::text, 'restricted'::text])))
)
WITH (fillfactor='85', autovacuum_vacuum_scale_factor='0.02');

CREATE TABLE boards.board_member (
    board_id uuid NOT NULL,
    principal uuid NOT NULL,
    role text NOT NULL,
    created_at timestamp with time zone NOT NULL,
    created_by uuid NOT NULL,
    CONSTRAINT board_member_role_check CHECK ((role = ANY (ARRAY['viewer'::text, 'commenter'::text, 'editor'::text, 'owner'::text])))
);

CREATE TABLE boards.collab_leader (
    id bigint NOT NULL,
    epoch bigint NOT NULL,
    instance text NOT NULL,
    acquired_at timestamp with time zone NOT NULL,
    CONSTRAINT collab_leader_id_check CHECK ((id = 1))
);

CREATE TABLE boards.demo_record (
    slug text NOT NULL,
    entity_key text NOT NULL,
    kind text NOT NULL,
    version bigint NOT NULL,
    doc_seq bigint,
    created_at timestamp with time zone NOT NULL
);

CREATE TABLE boards.doc_client (
    doc_id uuid NOT NULL,
    client_id bigint NOT NULL,
    actor_id uuid NOT NULL,
    seen_at timestamp with time zone NOT NULL
)
WITH (fillfactor='80', autovacuum_vacuum_scale_factor='0.02');

CREATE TABLE boards.doc_request (
    id uuid NOT NULL,
    doc_id uuid NOT NULL,
    kind text NOT NULL,
    body jsonb NOT NULL,
    caller jsonb NOT NULL,
    created_at timestamp with time zone NOT NULL,
    deadline timestamp with time zone NOT NULL,
    result jsonb,
    finished_at timestamp with time zone
)
WITH (fillfactor='70', autovacuum_vacuum_scale_factor='0.01', autovacuum_vacuum_threshold='100');

CREATE TABLE boards.doc_snapshot (
    doc_id uuid NOT NULL,
    upto_seq bigint NOT NULL,
    state bytea NOT NULL,
    state_vector bytea NOT NULL,
    created_at timestamp with time zone NOT NULL
)
WITH (fillfactor='80', autovacuum_vacuum_scale_factor='0.02');

CREATE TABLE boards.doc_update (
    seq bigint NOT NULL,
    doc_id uuid NOT NULL,
    update bytea NOT NULL,
    actor_ids uuid[] NOT NULL,
    agent_edit_id uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT doc_update_update_check CHECK ((octet_length(update) <= 20971520))
)
WITH (autovacuum_vacuum_scale_factor='0.01', autovacuum_vacuum_insert_scale_factor='0.05', autovacuum_analyze_scale_factor='0.05', toast.autovacuum_vacuum_scale_factor='0.02');

ALTER TABLE boards.doc_update ALTER COLUMN seq ADD GENERATED ALWAYS AS IDENTITY (
    SEQUENCE NAME boards.doc_update_seq_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1
);

CREATE TABLE boards.folder (
    id uuid NOT NULL,
    name text NOT NULL,
    version bigint DEFAULT 1 NOT NULL,
    created_at timestamp with time zone NOT NULL,
    updated_at timestamp with time zone NOT NULL,
    project_id uuid NOT NULL,
    CONSTRAINT folder_name_check CHECK (((char_length(name) >= 1) AND (char_length(name) <= 80)))
);

CREATE TABLE boards.item_index (
    board_id uuid NOT NULL,
    item_id text NOT NULL COLLATE pg_catalog."C",
    type text NOT NULL,
    text text DEFAULT ''::text NOT NULL,
    ref text,
    frame_id text,
    bbox_x double precision DEFAULT 0 NOT NULL,
    bbox_y double precision DEFAULT 0 NOT NULL,
    bbox_w double precision DEFAULT 0 NOT NULL,
    bbox_h double precision DEFAULT 0 NOT NULL,
    updated_at timestamp with time zone NOT NULL,
    CONSTRAINT item_index_item_id_check CHECK ((item_id ~ '^[A-Za-z0-9_-]{12}$'::text))
)
WITH (fillfactor='80', autovacuum_vacuum_scale_factor='0.02');

CREATE TABLE boards.purge_fence (
    id boolean DEFAULT true NOT NULL,
    purging_since timestamp with time zone,
    CONSTRAINT purge_fence_id_check CHECK (id)
);

CREATE TABLE boards.thumbnail_retirement (
    board_id uuid NOT NULL,
    file_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    erasure_request uuid
);

CREATE TABLE boards.tool_request (
    actor_key text NOT NULL,
    idempotency_key text NOT NULL,
    tool text NOT NULL,
    request_hash text NOT NULL,
    result jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    board_id uuid
)
WITH (fillfactor='70', autovacuum_vacuum_scale_factor='0.01', autovacuum_vacuum_threshold='100');

CREATE TABLE boards.user_shortcut (
    user_id uuid NOT NULL,
    bindings jsonb NOT NULL,
    updated_at timestamp with time zone NOT NULL
);

CREATE TABLE boards.version (
    id uuid NOT NULL,
    board_id uuid NOT NULL,
    kind text NOT NULL,
    label text,
    doc_seq bigint NOT NULL,
    state bytea NOT NULL,
    -- As in the module's table.
    -- squawk-ignore prefer-bigint-over-int
    item_count integer NOT NULL,
    created_at timestamp with time zone NOT NULL,
    created_by uuid NOT NULL,
    CONSTRAINT version_item_count_check CHECK ((item_count >= 0)),
    CONSTRAINT version_kind_check CHECK ((kind = ANY (ARRAY['manual'::text, 'auto'::text]))),
    CONSTRAINT version_label_check CHECK ((char_length(label) <= 255)),
    CONSTRAINT version_manual_label_check CHECK (((kind <> 'manual'::text) OR (label IS NOT NULL)))
);

CREATE TABLE boards.viewer_sample (
    board_id uuid NOT NULL,
    bucket_start timestamp with time zone NOT NULL,
    -- As in the module's table.
    -- squawk-ignore prefer-bigint-over-int
    peak_viewers integer NOT NULL,
    -- As in the module's table.
    -- squawk-ignore prefer-bigint-over-int
    peak_editors integer NOT NULL,
    CONSTRAINT viewer_sample_peak_editors_check CHECK ((peak_editors >= 0)),
    CONSTRAINT viewer_sample_peak_viewers_check CHECK ((peak_viewers >= 0))
)
WITH (fillfactor='80', autovacuum_vacuum_scale_factor='0.02');

ALTER TABLE boards.agent_edit
    ADD CONSTRAINT agent_edit_pkey PRIMARY KEY (id);
ALTER TABLE boards.apply_ledger
    ADD CONSTRAINT apply_ledger_pkey PRIMARY KEY (proposal_id, operation);
ALTER TABLE boards.board_member
    ADD CONSTRAINT board_member_pkey PRIMARY KEY (board_id, principal);
ALTER TABLE boards.board
    ADD CONSTRAINT board_number_key UNIQUE (number);
ALTER TABLE boards.board
    ADD CONSTRAINT board_pkey PRIMARY KEY (id);
ALTER TABLE boards.collab_leader
    ADD CONSTRAINT collab_leader_pkey PRIMARY KEY (id);
ALTER TABLE boards.demo_record
    ADD CONSTRAINT demo_record_pkey PRIMARY KEY (slug);
ALTER TABLE boards.doc_client
    ADD CONSTRAINT doc_client_pkey PRIMARY KEY (doc_id, client_id);
ALTER TABLE boards.doc_request
    ADD CONSTRAINT doc_request_pkey PRIMARY KEY (id);
ALTER TABLE boards.doc_snapshot
    ADD CONSTRAINT doc_snapshot_pkey PRIMARY KEY (doc_id);
ALTER TABLE boards.doc_update
    ADD CONSTRAINT doc_update_pkey PRIMARY KEY (seq);
ALTER TABLE boards.folder
    ADD CONSTRAINT folder_pkey PRIMARY KEY (id);
ALTER TABLE boards.item_index
    ADD CONSTRAINT item_index_pkey PRIMARY KEY (board_id, item_id);
ALTER TABLE boards.purge_fence
    ADD CONSTRAINT purge_fence_pkey PRIMARY KEY (id);
ALTER TABLE boards.thumbnail_retirement
    ADD CONSTRAINT thumbnail_retirement_pkey PRIMARY KEY (board_id, file_id);
ALTER TABLE boards.tool_request
    ADD CONSTRAINT tool_request_pkey PRIMARY KEY (actor_key, idempotency_key);
ALTER TABLE boards.user_shortcut
    ADD CONSTRAINT user_shortcut_pkey PRIMARY KEY (user_id);
ALTER TABLE boards.version
    ADD CONSTRAINT version_pkey PRIMARY KEY (id);
ALTER TABLE boards.viewer_sample
    ADD CONSTRAINT viewer_sample_pkey PRIMARY KEY (board_id, bucket_start);
CREATE INDEX agent_edit_board ON boards.agent_edit USING btree (board_id, created_at);
CREATE UNIQUE INDEX agent_edit_idempotency ON boards.agent_edit USING btree (board_id, source_ref, idempotency_key) WHERE (idempotency_key IS NOT NULL);
CREATE INDEX agent_edit_source ON boards.agent_edit USING btree (source_ref, created_at);
CREATE INDEX board_acl ON boards.board USING gin (acl_principals);
CREATE INDEX board_folder ON boards.board USING btree (folder_id) WHERE (folder_id IS NOT NULL);
CREATE INDEX board_member_principal ON boards.board_member USING btree (principal);
CREATE INDEX board_owner ON boards.board USING btree (owner_id) WHERE (deleted_at IS NULL);
CREATE INDEX board_project_idx ON boards.board USING btree (project_id) WHERE (project_id IS NOT NULL);
CREATE INDEX board_starred ON boards.board USING gin (starred_by);
CREATE INDEX board_templates ON boards.board USING btree (template_scope, template_category) WHERE (is_template AND (deleted_at IS NULL));
CREATE INDEX board_trashed ON boards.board USING btree (deleted_at) WHERE (deleted_at IS NOT NULL);
CREATE INDEX board_updated ON boards.board USING btree (updated_at DESC, id) WHERE (deleted_at IS NULL);
CREATE INDEX doc_request_created ON boards.doc_request USING btree (created_at);
CREATE INDEX doc_request_doc_idx ON boards.doc_request USING btree (doc_id);
CREATE INDEX doc_update_doc_seq ON boards.doc_update USING btree (doc_id, seq);
CREATE INDEX folder_project_idx ON boards.folder USING btree (project_id) WHERE (project_id IS NOT NULL);
CREATE UNIQUE INDEX folder_project_name ON boards.folder USING btree (project_id, lower(name));
CREATE INDEX item_index_frame ON boards.item_index USING btree (board_id, frame_id) WHERE (frame_id IS NOT NULL);
CREATE INDEX item_index_ref ON boards.item_index USING btree (board_id, ref) WHERE (ref IS NOT NULL);
CREATE INDEX tool_request_created_at ON boards.tool_request USING btree (created_at);
CREATE INDEX version_board_created ON boards.version USING btree (board_id, created_at DESC);
ALTER TABLE boards.agent_edit
    ADD CONSTRAINT agent_edit_board_id_fkey FOREIGN KEY (board_id) REFERENCES boards.board(id) ON DELETE CASCADE;
ALTER TABLE boards.board
    ADD CONSTRAINT board_created_by_fkey FOREIGN KEY (created_by) REFERENCES identity."user"(id);
ALTER TABLE boards.board
    ADD CONSTRAINT board_deleted_by_fkey FOREIGN KEY (deleted_by) REFERENCES identity."user"(id);
ALTER TABLE boards.board
    ADD CONSTRAINT board_folder_id_fkey FOREIGN KEY (folder_id) REFERENCES boards.folder(id) ON DELETE SET NULL;
ALTER TABLE boards.board_member
    ADD CONSTRAINT board_member_board_id_fkey FOREIGN KEY (board_id) REFERENCES boards.board(id) ON DELETE CASCADE;
ALTER TABLE boards.board_member
    ADD CONSTRAINT board_member_created_by_fkey FOREIGN KEY (created_by) REFERENCES identity."user"(id);
ALTER TABLE boards.board
    ADD CONSTRAINT board_owner_id_fkey FOREIGN KEY (owner_id) REFERENCES identity."user"(id);
ALTER TABLE boards.board
    ADD CONSTRAINT board_project_fk FOREIGN KEY (project_id) REFERENCES projects.project(id);
ALTER TABLE boards.board
    ADD CONSTRAINT board_updated_by_fkey FOREIGN KEY (updated_by) REFERENCES identity."user"(id);
ALTER TABLE boards.doc_client
    ADD CONSTRAINT doc_client_doc_id_fkey FOREIGN KEY (doc_id) REFERENCES boards.board(id) ON DELETE CASCADE;
ALTER TABLE boards.doc_request
    ADD CONSTRAINT doc_request_doc_id_fkey FOREIGN KEY (doc_id) REFERENCES boards.board(id) ON DELETE CASCADE;
ALTER TABLE boards.doc_snapshot
    ADD CONSTRAINT doc_snapshot_doc_id_fkey FOREIGN KEY (doc_id) REFERENCES boards.board(id) ON DELETE CASCADE;
ALTER TABLE boards.doc_update
    ADD CONSTRAINT doc_update_doc_id_fkey FOREIGN KEY (doc_id) REFERENCES boards.board(id) ON DELETE CASCADE;
ALTER TABLE boards.folder
    ADD CONSTRAINT folder_project_fk FOREIGN KEY (project_id) REFERENCES projects.project(id);
ALTER TABLE boards.item_index
    ADD CONSTRAINT item_index_board_id_fkey FOREIGN KEY (board_id) REFERENCES boards.board(id) ON DELETE CASCADE;
ALTER TABLE boards.thumbnail_retirement
    ADD CONSTRAINT thumbnail_retirement_board_id_fkey FOREIGN KEY (board_id) REFERENCES boards.board(id) ON DELETE CASCADE;
ALTER TABLE boards.version
    ADD CONSTRAINT version_board_id_fkey FOREIGN KEY (board_id) REFERENCES boards.board(id) ON DELETE CASCADE;
ALTER TABLE boards.version
    ADD CONSTRAINT version_created_by_fkey FOREIGN KEY (created_by) REFERENCES identity."user"(id);
ALTER TABLE boards.viewer_sample
    ADD CONSTRAINT viewer_sample_board_id_fkey FOREIGN KEY (board_id) REFERENCES boards.board(id) ON DELETE CASCADE;

-- Work that writes reads this row first. In the server a purge sets it; the purge of an installed
-- plugin drops the whole schema.
INSERT INTO boards.purge_fence (id) VALUES (true);
