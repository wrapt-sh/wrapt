-- create_notes: the tables of the Notes module (plan WK2a D2; ADR-0003, ADR-0032).
-- Spaces and members, the page tree, the collaboration store (updates, snapshots, clients, the
-- leader row, requests), projections, the agent "before" versions and edit records, the apply
-- ledger and the consumer dedupe table. No enums, functions or triggers: states are text + CHECK.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE notes.space (
    id uuid PRIMARY KEY,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    icon text CHECK (char_length(icon) <= 64),
    kind text NOT NULL CHECK (kind IN ('workspace', 'restricted', 'private')),
    owner_id uuid REFERENCES identity."user" (id),
    rank text COLLATE "C" NOT NULL,
    default_role text NOT NULL DEFAULT 'editor' CHECK (default_role IN ('viewer', 'commenter', 'editor')),
    default_agent_policy text NOT NULL DEFAULT 'direct' CHECK (default_agent_policy IN ('direct', 'review', 'read_only')),
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    CONSTRAINT space_private_owner_check CHECK ((kind = 'private') = (owner_id IS NOT NULL))
);

CREATE UNIQUE INDEX space_private_owner ON notes.space (owner_id) WHERE kind = 'private';
CREATE INDEX space_rank ON notes.space (rank, id);

CREATE TABLE notes.space_member (
    space_id uuid NOT NULL REFERENCES notes.space (id),
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    role text NOT NULL CHECK (role IN ('viewer', 'commenter', 'editor', 'admin')),
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    PRIMARY KEY (space_id, user_id)
);

CREATE INDEX space_member_user ON notes.space_member (user_id);

CREATE TABLE notes.note (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    version bigint NOT NULL DEFAULT 1,
    visibility text NOT NULL DEFAULT 'org' CHECK (visibility IN ('org', 'restricted')),
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_class text,
    space_id uuid NOT NULL REFERENCES notes.space (id),
    parent_id uuid REFERENCES notes.note (id),
    rank text COLLATE "C" NOT NULL,
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 255),
    icon text CHECK (char_length(icon) <= 64),
    owner_id uuid NOT NULL REFERENCES identity."user" (id),
    agent_policy text CHECK (agent_policy IN ('direct', 'review', 'read_only')),
    trash_batch uuid,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    deleted_at timestamptz,
    CONSTRAINT note_trash_batch_check CHECK ((deleted_at IS NULL) = (trash_batch IS NULL))
);

CREATE UNIQUE INDEX note_sibling_rank ON notes.note (
    space_id, (COALESCE(parent_id, '00000000-0000-0000-0000-000000000000'::uuid)), rank
) WHERE deleted_at IS NULL;
CREATE INDEX note_parent ON notes.note (parent_id) WHERE deleted_at IS NULL;
CREATE INDEX note_trashed ON notes.note (deleted_at) WHERE deleted_at IS NOT NULL;
CREATE INDEX note_acl ON notes.note USING gin (acl_principals);

-- ADR-0032: the append-only update log, one snapshot per note, the client-id hint table and
-- the single leader row.
CREATE TABLE notes.doc_update (
    seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    note_id uuid NOT NULL REFERENCES notes.note (id) ON DELETE CASCADE,
    update bytea NOT NULL CHECK (octet_length(update) <= 20971520),
    actor_ids uuid[] NOT NULL,
    agent_edit_id uuid,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX doc_update_note_seq ON notes.doc_update (note_id, seq);

CREATE TABLE notes.doc_snapshot (
    note_id uuid PRIMARY KEY REFERENCES notes.note (id) ON DELETE CASCADE,
    upto_seq bigint NOT NULL,
    state bytea NOT NULL,
    state_vector bytea NOT NULL,
    created_at timestamptz NOT NULL
);

CREATE TABLE notes.doc_client (
    note_id uuid NOT NULL REFERENCES notes.note (id) ON DELETE CASCADE,
    client_id bigint NOT NULL,
    actor_id uuid NOT NULL,
    seen_at timestamptz NOT NULL,
    PRIMARY KEY (note_id, client_id)
);

CREATE TABLE notes.collab_leader (
    id bigint PRIMARY KEY CHECK (id = 1),
    epoch bigint NOT NULL,
    instance text NOT NULL,
    acquired_at timestamptz NOT NULL
);

-- Server-side operations from any process, queued for the leader (D10).
CREATE TABLE notes.doc_request (
    id uuid PRIMARY KEY,
    note_id uuid NOT NULL REFERENCES notes.note (id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('apply_ops', 'validate_ops', 'handler_apply', 'handler_revert', 'revert_edit', 'render_live', 'append_child_page')),
    body jsonb NOT NULL,
    caller jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    deadline timestamptz NOT NULL,
    result jsonb,
    finished_at timestamptz
);

CREATE INDEX doc_request_created ON notes.doc_request (created_at);

-- Derived content of the current document and the last day of Markdown for read windows.
CREATE TABLE notes.projection (
    note_id uuid PRIMARY KEY REFERENCES notes.note (id) ON DELETE CASCADE,
    doc_seq bigint NOT NULL,
    markdown text NOT NULL,
    doc_json jsonb NOT NULL,
    plain_text text NOT NULL,
    outline jsonb NOT NULL,
    block_index jsonb NOT NULL,
    refs jsonb NOT NULL,
    sections jsonb NOT NULL,
    size_bytes bigint NOT NULL,
    projected_at timestamptz NOT NULL
);

CREATE TABLE notes.projection_history (
    note_id uuid NOT NULL REFERENCES notes.note (id) ON DELETE CASCADE,
    doc_seq bigint NOT NULL,
    markdown bytea NOT NULL,
    block_index jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (note_id, doc_seq)
);

CREATE INDEX projection_history_created ON notes.projection_history (created_at);

CREATE TABLE notes.version (
    id uuid PRIMARY KEY,
    note_id uuid NOT NULL REFERENCES notes.note (id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('agent_before')),
    doc_seq bigint NOT NULL,
    state bytea NOT NULL,
    authors jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id)
);

CREATE INDEX version_note_created ON notes.version (note_id, created_at);

CREATE TABLE notes.agent_edit (
    id uuid PRIMARY KEY,
    note_id uuid NOT NULL REFERENCES notes.note (id) ON DELETE CASCADE,
    actor jsonb NOT NULL,
    source_ref text NOT NULL,
    proposal_id uuid,
    idempotency_key text,
    ops jsonb NOT NULL,
    before jsonb NOT NULL,
    after_hashes jsonb NOT NULL,
    inserted text[] NOT NULL DEFAULT '{}',
    doc_seq_before bigint NOT NULL,
    doc_seq_after bigint NOT NULL,
    summary jsonb NOT NULL,
    reverted_at timestamptz,
    reverted_by uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL
);

CREATE UNIQUE INDEX agent_edit_idempotency ON notes.agent_edit (note_id, source_ref, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
CREATE INDEX agent_edit_source ON notes.agent_edit (source_ref, created_at);
CREATE INDEX agent_edit_note ON notes.agent_edit (note_id, created_at);

-- Apply handler ledger (module author guide section 5, obligation 1).
CREATE TABLE notes.apply_ledger (
    proposal_id uuid NOT NULL,
    operation text NOT NULL,
    fenced_through bigint NOT NULL DEFAULT 0,
    result jsonb,
    PRIMARY KEY (proposal_id, operation)
);

-- The standard consumer dedupe table (harness_events::dedupe).
CREATE TABLE notes.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);
