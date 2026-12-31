//! Two installed plugins with logins of their own: `tasks` (`T`) and `notes` (`N`), and the
//! server.

use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, PgPool, raw_sql};
use uuid::Uuid;
use wrapt_core::refs::Prefix;
use wrapt_plugin_db::plugins::{KeyPrefix, LinkKind, PluginRights, grant_roles, register};
use wrapt_testkit::TestDb;

pub const TASKS: &str = "wrapt_test_plugin_tasks";
pub const NOTES: &str = "wrapt_test_plugin_notes";
pub const ALICE: Uuid = Uuid::from_u128(0xa11ce);
pub const BOB: Uuid = Uuid::from_u128(0xb0b);

pub struct World {
    pub db: TestDb,
    /// The login of the plugin `tasks`.
    pub tasks: PgPool,
    /// The login of the plugin `notes`.
    pub notes: PgPool,
}

/// The rights the two plugins get; a test may change them.
pub fn rights(id: &str) -> PluginRights {
    let (login, prefix, entity_type, children) = match id {
        "tasks" => (TASKS, "T", "task", vec![]),
        _ => (NOTES, "N", "note", vec!["part".to_owned()]),
    };
    PluginRights {
        id: id.to_owned(),
        login: Some(login.to_owned()),
        foundation: false,
        modules: vec![id.to_owned()],
        prefixes: vec![KeyPrefix {
            prefix: Prefix::new(prefix),
            module: id.to_owned(),
            entity_type: entity_type.to_owned(),
            children,
            autodetect: true,
        }],
        namespaces: vec![format!("{id}_ext")],
        link_kinds: vec![LinkKind {
            kind: format!("{id}_blocks"),
            label: "blocks".to_owned(),
            inverse_label: "blocked by".to_owned(),
            symmetric: false,
            module: id.to_owned(),
            allowed_from: None,
            allowed_to: None,
        }],
        shared_link_kinds: ["created_from", "relates_to"].map(str::to_owned).to_vec(),
        events: vec!["comments.comment.created".to_owned()],
        jobs: vec![format!("{id}.sweep")],
        queues: vec!["default".to_owned()],
    }
}

pub async fn world() -> World {
    let db = TestDb::new().await.unwrap();
    let mut tx = db.admin().begin().await.unwrap();
    for login in [TASKS, NOTES] {
        raw_sql(AssertSqlSafe(format!(
            "DO $$ BEGIN CREATE ROLE {login} NOLOGIN; EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$"
        )))
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    for (id, name) in [(ALICE, "alice"), (BOB, "bob")] {
        sqlx::query("INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) VALUES ($1, $2 || '@wrapt.example', '@' || $2, $2, 'member', 'active', now(), now())")
            .bind(id)
            .bind(name)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    for (kind, symmetric) in [
        ("created_from", false),
        ("relates_to", true),
        ("mentions", false),
        ("about", false),
    ] {
        sqlx::query(
            "INSERT INTO graph.link_kind (kind, label, inverse_label, \"symmetric\", owner_module) \
             VALUES ($1, $1, $1, $2, 'graph') ON CONFLICT DO NOTHING",
        )
        .bind(kind)
        .bind(symmetric)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    for (id, login) in [("tasks", TASKS), ("notes", NOTES)] {
        let mut tx = db.admin().begin().await.unwrap();
        grant_roles(&mut tx, login, login).await.unwrap();
        register(&mut tx, &rights(id), &["graph", "identity"])
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let (tasks, notes) = (login(&db, TASKS), login(&db, NOTES));
    World { db, tasks, notes }
}

/// Connections of one login. The server is reached as its owner, who then becomes the login for
/// the whole session: `session_user` is the plugin's, as with a password of its own.
pub fn login(db: &TestDb, role: &'static str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(3)
        .after_connect(move |conn, _| {
            Box::pin(async move {
                raw_sql(AssertSqlSafe(format!("SET SESSION AUTHORIZATION {role}")))
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_lazy_with((*db.admin().connect_options()).clone())
}

/// Who writes, as the server puts it into events.
pub fn origin() -> Value {
    json!({
        "actor": {"type": "user", "id": ALICE},
        "user_id": ALICE,
        "correlation_id": Uuid::from_u128(7),
    })
}

/// A record of the plugin whose prefix it is.
pub async fn record(pool: &PgPool, prefix: &str, title: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("SELECT wrapt_api_v1.entity_add($1)")
        .bind(json!({"id": id, "prefix": prefix, "title": title, "visibility": "org"}))
        .execute(pool)
        .await
        .unwrap();
    id
}

/// The SQLSTATE of a statement that must fail.
pub fn code<T: std::fmt::Debug>(result: Result<T, sqlx::Error>) -> String {
    let error = result.expect_err("the statement must fail");
    error
        .as_database_error()
        .unwrap_or_else(|| panic!("not a database error: {error}"))
        .code()
        .unwrap()
        .into_owned()
}

pub const REFUSED: &str = "42501";

/// The events of one type, oldest first: subject, payload and who may see it.
pub async fn events(w: &World, event_type: &str) -> Vec<(Uuid, Value, Value)> {
    sqlx::query_as("SELECT subject_id, payload, acl FROM events.outbox WHERE type = $1 ORDER BY id")
        .bind(event_type)
        .fetch_all(w.db.admin())
        .await
        .unwrap()
}
