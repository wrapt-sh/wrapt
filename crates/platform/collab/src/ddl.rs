//! The canonical tables of [`PgCollabStore`](crate::PgCollabStore) (ADR-0101 section 3, the shape
//! of ADR-0032's tables with the generic column name `doc_id`).
//!
//! A module that uses the Postgres store puts [`ddl`]'s statements in its migration (Notes'
//! migration `create_notes` holds the same tables with `note_id`; BD1b moves it to this shape).
//! The statements are plain tables, keys, checks and indexes: no schema creation, no roles, no
//! grants. The migrator role of the module owns what they create and the module's role gets its
//! DML privileges the usual way (ADR-0003).

use wrapt_db::Schema;

/// The statements that create `doc_update`, `doc_snapshot`, `doc_client`, `collab_leader` and
/// `doc_request` in `schema`, each document table referencing `doc_table` (a qualified table
/// name such as `boards.board`) through its `id uuid` primary key with `ON DELETE CASCADE`.
///
/// # Panics
/// Never for a [`Schema`]; `doc_table` is inserted as given and must be a trusted identifier.
#[must_use]
pub fn ddl(schema: &Schema, doc_table: &str) -> String {
    format!(
        "-- ADR-0101/ADR-0032: the append-only update log, one snapshot per document, the client-id
-- hint table, the single leader row and the queue of server operations.
CREATE TABLE {schema}.doc_update (
    seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    doc_id uuid NOT NULL REFERENCES {doc_table} (id) ON DELETE CASCADE,
    update bytea NOT NULL CHECK (octet_length(update) <= 20971520),
    actor_ids uuid[] NOT NULL,
    agent_edit_id uuid,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX doc_update_doc_seq ON {schema}.doc_update (doc_id, seq);

CREATE TABLE {schema}.doc_snapshot (
    doc_id uuid PRIMARY KEY REFERENCES {doc_table} (id) ON DELETE CASCADE,
    upto_seq bigint NOT NULL,
    state bytea NOT NULL,
    state_vector bytea NOT NULL,
    created_at timestamptz NOT NULL
);

CREATE TABLE {schema}.doc_client (
    doc_id uuid NOT NULL REFERENCES {doc_table} (id) ON DELETE CASCADE,
    client_id bigint NOT NULL,
    actor_id uuid NOT NULL,
    seen_at timestamptz NOT NULL,
    PRIMARY KEY (doc_id, client_id)
);

CREATE TABLE {schema}.collab_leader (
    id bigint PRIMARY KEY CHECK (id = 1),
    epoch bigint NOT NULL,
    instance text NOT NULL,
    acquired_at timestamptz NOT NULL
);

CREATE TABLE {schema}.doc_request (
    id uuid PRIMARY KEY,
    doc_id uuid NOT NULL REFERENCES {doc_table} (id) ON DELETE CASCADE,
    kind text NOT NULL,
    body jsonb NOT NULL,
    caller jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    deadline timestamptz NOT NULL,
    result jsonb,
    finished_at timestamptz
);

CREATE INDEX doc_request_created ON {schema}.doc_request (created_at);
CREATE INDEX doc_request_doc_idx ON {schema}.doc_request (doc_id);
"
    )
}
