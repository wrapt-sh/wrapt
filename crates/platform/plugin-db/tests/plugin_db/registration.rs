//! What a package may claim when it is installed: names of its own only, and nothing of the server
//! or of a plugin that is there already.

use sqlx::PgConnection;
use uuid::Uuid;
use wrapt_core::refs::Prefix;
use wrapt_plugin_db::plugins::{KeyPrefix, LinkKind, PluginRights, RegisterError, register};

use crate::support::*;

/// What the server has compiled in.
const CORE: [&str; 3] = ["graph", "identity", "threads"];

fn sample() -> PluginRights {
    let of = rights("tasks");
    PluginRights {
        id: "sample".to_owned(),
        login: None,
        modules: vec!["sample".to_owned()],
        prefixes: vec![KeyPrefix {
            prefix: Prefix::new("SA"),
            module: "sample".to_owned(),
            entity_type: "sample".to_owned(),
            ..of.prefixes[0].clone()
        }],
        namespaces: vec!["sample_ext".to_owned()],
        link_kinds: vec![LinkKind {
            kind: "sample_blocks".to_owned(),
            module: "sample".to_owned(),
            ..of.link_kinds[0].clone()
        }],
        jobs: vec!["sample.sweep".to_owned()],
        queues: vec!["sample".to_owned(), "sample_slow".to_owned()],
        ..of
    }
}

/// The server's prefix, link kind and queue, and a record of the server with a key from outside.
async fn threads(w: &World) {
    for statement in [
        "INSERT INTO graph.prefix (prefix, module, entity_type, autodetect) VALUES ('TH', 'threads', 'thread', true)",
        "INSERT INTO graph.link_kind (kind, label, inverse_label, \"symmetric\", owner_module) \
         VALUES ('continues', 'continues', 'continued by', false, 'threads')",
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility) \
         VALUES (gen_random_uuid(), 'outside:1', 'threads', 'run', 'One', 'org')",
    ] {
        sqlx::query(statement).execute(w.db.admin()).await.unwrap();
    }
}

/// How many rows the registration of `sample` wrote.
async fn written(conn: &mut PgConnection) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM wrapt_foundation_v1.plugin WHERE id = 'sample') \
         + (SELECT count(*) FROM wrapt_foundation_v1.plugin_right WHERE plugin_id = 'sample') \
         + (SELECT count(*) FROM graph.prefix WHERE prefix = 'SA') \
         + (SELECT count(*) FROM graph.link_kind WHERE kind = 'sample_blocks')",
    )
    .fetch_one(conn)
    .await
    .unwrap()
}

type Change = fn(&mut PluginRights);

/// The error of a registration with `change`, which leaves nothing behind.
async fn refused(w: &World, what: &str, change: Change) -> RegisterError {
    let mut p = sample();
    change(&mut p);
    let mut tx = w.db.admin().begin().await.unwrap();
    let error = register(&mut tx, &p, &CORE)
        .await
        .err()
        .unwrap_or_else(|| panic!("{what} was accepted"));
    // In the same transaction: the caller need not roll it back.
    assert_eq!(written(&mut tx).await, 0, "{what}");
    error
}

#[tokio::test]
async fn a_plugin_claims_names_of_its_own_modules_only() {
    let w = world().await;
    threads(&w).await;
    let cases: [(&str, Change); 7] = [
        ("the prefix of a module of the server", |p| {
            p.prefixes[0].prefix = Prefix::new("TH");
            p.prefixes[0].module = "threads".to_owned();
        }),
        ("a new prefix for a module of the server", |p| {
            p.prefixes[0].module = "threads".to_owned();
        }),
        ("a link kind of a module of the server", |p| {
            p.link_kinds[0].kind = "continues".to_owned();
            p.link_kinds[0].module = "threads".to_owned();
        }),
        ("a new link kind for a module of the server", |p| {
            p.link_kinds[0].module = "threads".to_owned();
        }),
        ("a job of the server", |p| {
            p.jobs.push("threads.run".to_owned());
        }),
        ("a queue of the server", |p| {
            p.queues.push("default".to_owned());
        }),
        ("a queue that only looks like its own", |p| {
            p.queues.push("samples".to_owned());
        }),
    ];
    for (what, change) in cases {
        let error = refused(&w, what, change).await;
        assert!(
            matches!(error, RegisterError::NotOwn { .. }),
            "{what}: {error}"
        );
    }
}

#[tokio::test]
async fn a_name_that_somebody_has_already_is_refused() {
    let w = world().await;
    threads(&w).await;
    let cases: [(&str, &str, Change); 12] = [
        ("the id of the server's module", "wrapt", |p| {
            p.id = "threads".to_owned();
        }),
        ("a module of the server", "wrapt", |p| {
            p.modules.push("threads".to_owned());
        }),
        ("the module of another plugin", "tasks", |p| {
            p.modules.push("tasks".to_owned());
        }),
        ("a prefix of the server", "threads", |p| {
            p.prefixes[0].prefix = Prefix::new("TH");
        }),
        ("a prefix of another plugin", "tasks", |p| {
            p.prefixes[0].prefix = Prefix::new("T");
        }),
        ("a prefix of the Directory", "directory", |p| {
            p.prefixes[0].prefix = Prefix::new("C");
        }),
        ("the kind of records of the server", "threads", |p| {
            p.prefixes[0].entity_type = "thread".to_owned();
        }),
        ("a link kind of the server", "threads", |p| {
            p.link_kinds[0].kind = "continues".to_owned();
        }),
        ("a link kind that plugins share", "graph", |p| {
            p.link_kinds[0].kind = "relates_to".to_owned();
        }),
        ("a link kind of another plugin", "notes", |p| {
            p.link_kinds[0].kind = "notes_blocks".to_owned();
        }),
        ("a namespace of another plugin", "tasks", |p| {
            p.namespaces.push("tasks_ext".to_owned());
        }),
        (
            "a namespace that the server has records in",
            "threads",
            |p| {
                p.namespaces.push("outside".to_owned());
            },
        ),
    ];
    for (what, by, change) in cases {
        let error = refused(&w, what, change).await;
        assert!(
            matches!(&error, RegisterError::Taken { owner, .. } if owner == by),
            "{what}: {error}"
        );
    }
}

#[tokio::test]
async fn only_link_kinds_of_wrapt_itself_can_be_approved_for_use() {
    let w = world().await;
    threads(&w).await;
    let cases: [(&str, Change); 3] = [
        ("a link kind of a module of the server", |p| {
            p.shared_link_kinds.push("continues".to_owned());
        }),
        ("a link kind of another plugin", |p| {
            p.shared_link_kinds.push("tasks_blocks".to_owned());
        }),
        ("a link kind that another plugin may bring later", |p| {
            p.shared_link_kinds.push("later_blocks".to_owned());
        }),
    ];
    for (what, change) in cases {
        let error = refused(&w, what, change).await;
        assert!(
            matches!(error, RegisterError::NotShared { .. }),
            "{what}: {error}"
        );
    }
}

/// An upgrade registers a plugin again, with its records and its prefixes there.
#[tokio::test]
async fn a_plugin_can_be_registered_again() {
    let w = world().await;
    threads(&w).await;
    for _ in 0..2 {
        let mut tx = w.db.admin().begin().await.unwrap();
        register(&mut tx, &sample(), &CORE).await.unwrap();
        assert!(written(&mut tx).await > 3);
        sqlx::query(
            "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility) \
             VALUES ($1, 'sample_ext:' || $1, 'sample', 'run', 'One', 'org')",
        )
        .bind(Uuid::now_v7())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
}
