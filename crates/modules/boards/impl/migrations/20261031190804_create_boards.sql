-- squawk-ignore-file prefer-bigint-over-int
-- create_boards: the tables of the Boards module (plan BD1b task 2; ADR-0101, ADR-0003).
-- Boards and members, the collaboration store (updates, snapshots, clients, the leader row,
-- requests), versions, the item index and the agent edit records. The `import_*` tables of
-- ADR-0102 are added by BD5. No enums, functions or triggers: states are text + CHECK.
-- The collaboration tables are exactly the canonical shape of `harness-collab` (BD1a), keyed by
-- `doc_id`.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE boards.board (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    version bigint NOT NULL DEFAULT 1,
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 255),
    description text NOT NULL DEFAULT '' CHECK (char_length(description) <= 10000),
    owner_id uuid NOT NULL REFERENCES identity."user" (id),
    visibility text NOT NULL DEFAULT 'org' CHECK (visibility IN ('org', 'restricted')),
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_class text,
    org_role text NOT NULL DEFAULT 'editor' CHECK (org_role IN ('viewer', 'commenter', 'editor')),
    agent_policy text NOT NULL DEFAULT 'direct' CHECK (agent_policy IN ('direct', 'review', 'read_only')),
    is_template boolean NOT NULL DEFAULT false,
    template_scope text CHECK (char_length(template_scope) <= 64),
    template_category text CHECK (char_length(template_category) <= 64),
    source jsonb,
    thumbnail_file_id uuid,
    item_count integer NOT NULL DEFAULT 0 CHECK (item_count >= 0),
    doc_seq bigint NOT NULL DEFAULT 0,
    starred_by uuid[] NOT NULL DEFAULT '{}',
    last_opened jsonb NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    deleted_at timestamptz,
    deleted_by uuid REFERENCES identity."user" (id),
    CONSTRAINT board_deleted_by_check CHECK (deleted_by IS NULL OR deleted_at IS NOT NULL),
    CONSTRAINT board_template_check CHECK (is_template OR (template_scope IS NULL AND template_category IS NULL))
);

CREATE INDEX board_owner ON boards.board (owner_id) WHERE deleted_at IS NULL;
CREATE INDEX board_updated ON boards.board (updated_at DESC, id) WHERE deleted_at IS NULL;
CREATE INDEX board_trashed ON boards.board (deleted_at) WHERE deleted_at IS NOT NULL;
CREATE INDEX board_templates ON boards.board (template_scope, template_category) WHERE is_template AND deleted_at IS NULL;
CREATE INDEX board_acl ON boards.board USING gin (acl_principals);
CREATE INDEX board_starred ON boards.board USING gin (starred_by);

-- `principal` is the canonical UUID of a user, a group or a membership set (ADR-0003).
CREATE TABLE boards.board_member (
    board_id uuid NOT NULL REFERENCES boards.board (id) ON DELETE CASCADE,
    principal uuid NOT NULL,
    role text NOT NULL CHECK (role IN ('viewer', 'commenter', 'editor', 'owner')),
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    PRIMARY KEY (board_id, principal)
);

CREATE INDEX board_member_principal ON boards.board_member (principal);

-- ADR-0101 section 3: the collaboration store, exactly `harness_collab::ddl(boards, "boards.board")`
-- (the canonical shape: the append-only update log, one snapshot per board, the client-id hint
-- table, the single leader row and the queue of server operations; all keyed by `doc_id`).
CREATE TABLE boards.doc_update (
    seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    doc_id uuid NOT NULL REFERENCES boards.board (id) ON DELETE CASCADE,
    update bytea NOT NULL CHECK (octet_length(update) <= 20971520),
    actor_ids uuid[] NOT NULL,
    agent_edit_id uuid,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX doc_update_doc_seq ON boards.doc_update (doc_id, seq);

CREATE TABLE boards.doc_snapshot (
    doc_id uuid PRIMARY KEY REFERENCES boards.board (id) ON DELETE CASCADE,
    upto_seq bigint NOT NULL,
    state bytea NOT NULL,
    state_vector bytea NOT NULL,
    created_at timestamptz NOT NULL
);

CREATE TABLE boards.doc_client (
    doc_id uuid NOT NULL REFERENCES boards.board (id) ON DELETE CASCADE,
    client_id bigint NOT NULL,
    actor_id uuid NOT NULL,
    seen_at timestamptz NOT NULL,
    PRIMARY KEY (doc_id, client_id)
);

CREATE TABLE boards.collab_leader (
    id bigint PRIMARY KEY CHECK (id = 1),
    epoch bigint NOT NULL,
    instance text NOT NULL,
    acquired_at timestamptz NOT NULL
);

CREATE TABLE boards.doc_request (
    id uuid PRIMARY KEY,
    doc_id uuid NOT NULL REFERENCES boards.board (id) ON DELETE CASCADE,
    kind text NOT NULL,
    body jsonb NOT NULL,
    caller jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    deadline timestamptz NOT NULL,
    result jsonb,
    finished_at timestamptz
);

CREATE INDEX doc_request_created ON boards.doc_request (created_at);

-- ADR-0101 section 4: full-state copies of the document. `state` is zstd-compressed.
CREATE TABLE boards.version (
    id uuid PRIMARY KEY,
    board_id uuid NOT NULL REFERENCES boards.board (id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('manual', 'auto')),
    label text CHECK (char_length(label) <= 255),
    doc_seq bigint NOT NULL,
    state bytea NOT NULL,
    item_count integer NOT NULL CHECK (item_count >= 0),
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    CONSTRAINT version_manual_label_check CHECK (kind <> 'manual' OR label IS NOT NULL)
);

CREATE INDEX version_board_created ON boards.version (board_id, created_at DESC);

-- ADR-0101 section 5: the projection of the document that search, agent reads and the frame
-- outline use. `bbox_*` is the item's bounding box in world coordinates.
CREATE TABLE boards.item_index (
    board_id uuid NOT NULL REFERENCES boards.board (id) ON DELETE CASCADE,
    item_id text COLLATE "C" NOT NULL CHECK (item_id ~ '^[A-Za-z0-9_-]{12}$'),
    type text NOT NULL,
    text text NOT NULL DEFAULT '',
    ref text,
    frame_id text,
    bbox_x double precision NOT NULL DEFAULT 0,
    bbox_y double precision NOT NULL DEFAULT 0,
    bbox_w double precision NOT NULL DEFAULT 0,
    bbox_h double precision NOT NULL DEFAULT 0,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (board_id, item_id)
);

CREATE INDEX item_index_ref ON boards.item_index (board_id, ref) WHERE ref IS NOT NULL;
CREATE INDEX item_index_frame ON boards.item_index (board_id, frame_id) WHERE frame_id IS NOT NULL;

-- ADR-0103: the agent edit records (unused until BD6).
CREATE TABLE boards.agent_edit (
    id uuid PRIMARY KEY,
    board_id uuid NOT NULL REFERENCES boards.board (id) ON DELETE CASCADE,
    actor jsonb NOT NULL,
    ops jsonb NOT NULL,
    before jsonb NOT NULL,
    created_at timestamptz NOT NULL
);

CREATE INDEX agent_edit_board ON boards.agent_edit (board_id, created_at);
