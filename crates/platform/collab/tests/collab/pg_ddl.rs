//! The canonical DDL: columns, keys, indexes, foreign keys and the identity of `seq`. BD1b's
//! migrations for Notes and Boards must create exactly this shape (Notes' `note_id` becomes
//! `doc_id`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::Row;

/// A column: name, data type, nullable.
type Column = (&'static str, &'static str, bool);

const TABLES: &[(&str, &[Column])] = &[
    (
        "doc_update",
        &[
            ("seq", "bigint", false),
            ("doc_id", "uuid", false),
            ("update", "bytea", false),
            ("actor_ids", "ARRAY", false),
            ("agent_edit_id", "uuid", true),
            ("created_at", "timestamp with time zone", false),
        ],
    ),
    (
        "doc_snapshot",
        &[
            ("doc_id", "uuid", false),
            ("upto_seq", "bigint", false),
            ("state", "bytea", false),
            ("state_vector", "bytea", false),
            ("created_at", "timestamp with time zone", false),
        ],
    ),
    (
        "doc_client",
        &[
            ("doc_id", "uuid", false),
            ("client_id", "bigint", false),
            ("actor_id", "uuid", false),
            ("seen_at", "timestamp with time zone", false),
        ],
    ),
    (
        "collab_leader",
        &[
            ("id", "bigint", false),
            ("epoch", "bigint", false),
            ("instance", "text", false),
            ("acquired_at", "timestamp with time zone", false),
        ],
    ),
    (
        "doc_request",
        &[
            ("id", "uuid", false),
            ("doc_id", "uuid", false),
            ("kind", "text", false),
            ("body", "jsonb", false),
            ("caller", "jsonb", false),
            ("created_at", "timestamp with time zone", false),
            ("deadline", "timestamp with time zone", false),
            ("result", "jsonb", true),
            ("finished_at", "timestamp with time zone", true),
        ],
    ),
];

#[tokio::test]
async fn the_columns_are_exactly_the_canonical_ones() {
    let test = support::scratch().await;
    for (table, columns) in TABLES {
        let rows = sqlx::query(
            "SELECT column_name, data_type, is_nullable FROM information_schema.columns
             WHERE table_schema = 'collabtest' AND table_name = $1 ORDER BY ordinal_position",
        )
        .bind(table)
        .fetch_all(test.admin())
        .await
        .unwrap();
        let found: Vec<(String, String, bool)> = rows
            .iter()
            .map(|r| {
                (
                    r.get("column_name"),
                    r.get("data_type"),
                    r.get::<String, _>("is_nullable") == "YES",
                )
            })
            .collect();
        let want: Vec<(String, String, bool)> = columns
            .iter()
            .map(|(n, t, null)| ((*n).to_owned(), (*t).to_owned(), *null))
            .collect();
        assert_eq!(found, want, "{table}");
    }
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables
         WHERE table_schema = 'collabtest' AND table_name <> 'doc' ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "collab_leader",
            "doc_client",
            "doc_request",
            "doc_snapshot",
            "doc_update"
        ]
    );
}

#[tokio::test]
async fn keys_checks_and_foreign_keys_are_canonical() {
    let test = support::scratch().await;
    let constraints: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT conrelid::regclass::text, contype::text, pg_get_constraintdef(oid)
         FROM pg_constraint WHERE connamespace = 'collabtest'::regnamespace
         ORDER BY 1, 2, 3",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    let want = [
        ("collabtest.collab_leader", "c", "CHECK ((id = 1))"),
        ("collabtest.collab_leader", "p", "PRIMARY KEY (id)"),
        ("collabtest.doc", "p", "PRIMARY KEY (id)"),
        (
            "collabtest.doc_client",
            "f",
            "FOREIGN KEY (doc_id) REFERENCES collabtest.doc(id) ON DELETE CASCADE",
        ),
        (
            "collabtest.doc_client",
            "p",
            "PRIMARY KEY (doc_id, client_id)",
        ),
        (
            "collabtest.doc_request",
            "f",
            "FOREIGN KEY (doc_id) REFERENCES collabtest.doc(id) ON DELETE CASCADE",
        ),
        ("collabtest.doc_request", "p", "PRIMARY KEY (id)"),
        (
            "collabtest.doc_snapshot",
            "f",
            "FOREIGN KEY (doc_id) REFERENCES collabtest.doc(id) ON DELETE CASCADE",
        ),
        ("collabtest.doc_snapshot", "p", "PRIMARY KEY (doc_id)"),
        (
            "collabtest.doc_update",
            "c",
            "CHECK ((octet_length(update) <= 20971520))",
        ),
        (
            "collabtest.doc_update",
            "f",
            "FOREIGN KEY (doc_id) REFERENCES collabtest.doc(id) ON DELETE CASCADE",
        ),
        ("collabtest.doc_update", "p", "PRIMARY KEY (seq)"),
    ];
    let want: Vec<(String, String, String)> = want
        .iter()
        .map(|(a, b, c)| ((*a).to_owned(), (*b).to_owned(), (*c).to_owned()))
        .collect();
    assert_eq!(constraints, want);
}

#[tokio::test]
async fn the_secondary_indexes_and_the_identity_are_canonical() {
    let test = support::scratch().await;
    let indexes: Vec<(String, String)> = sqlx::query_as(
        "SELECT tablename::text, indexdef FROM pg_indexes
         WHERE schemaname = 'collabtest' AND indexname NOT LIKE '%_pkey' ORDER BY 1, 2",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(
        indexes,
        [
            (
                "doc_request".to_owned(),
                "CREATE INDEX doc_request_created ON collabtest.doc_request USING btree (created_at)"
                    .to_owned()
            ),
            (
                "doc_request".to_owned(),
                "CREATE INDEX doc_request_doc_idx ON collabtest.doc_request USING btree (doc_id)"
                    .to_owned()
            ),
            (
                "doc_update".to_owned(),
                "CREATE INDEX doc_update_doc_seq ON collabtest.doc_update USING btree (doc_id, seq)"
                    .to_owned()
            ),
        ]
    );
    let identity: String = sqlx::query_scalar(
        "SELECT attidentity::text FROM pg_attribute
         WHERE attrelid = 'collabtest.doc_update'::regclass AND attname = 'seq'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(identity, "a", "seq is GENERATED ALWAYS AS IDENTITY");
}

#[tokio::test]
async fn the_ddl_names_the_schema_and_the_document_table_it_is_given() {
    let schema = wrapt_db::Schema::new("other_mod");
    let sql = wrapt_collab::ddl(&schema, "other_mod.board");
    assert!(sql.contains("CREATE TABLE other_mod.doc_update"));
    assert!(sql.contains("REFERENCES other_mod.board (id) ON DELETE CASCADE"));
    assert!(!sql.contains("collabtest"));
    assert!(
        !sql.contains("GRANT") && !sql.contains("CREATE ROLE") && !sql.contains("CREATE SCHEMA")
    );
}
