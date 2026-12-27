//! Helpers of the write-API tests (T7 to T9): registering fixture entities, lock-wait detection
//! and simulated concurrent lifecycle changes.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use sqlx::{PgPool, query, query_scalar};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::HumanKey;
use wrapt_db::Db;
use wrapt_graph::{Acl, Graph, NewEntity, NewExternal, Visibility};

use super::{GD, GraphDb, WG, gadgets_tx, widgets_tx};

pub fn new_widget(title: &str) -> NewEntity {
    NewEntity {
        id: Uuid::now_v7(),
        prefix: WG,
        title: title.to_owned(),
        chip_state: None,
        acl: Acl::org(),
    }
}

pub fn new_gadget(title: &str) -> NewEntity {
    NewEntity {
        prefix: GD,
        ..new_widget(title)
    }
}

pub fn restricted(principals: &[Uuid], data_class: Option<DataClass>) -> Acl {
    Acl {
        visibility: Visibility::Restricted,
        principals: principals.to_vec(),
        data_class,
    }
}

/// Registers a widget in its own committed transaction.
pub async fn widget(g: &GraphDb, title: &str) -> (Uuid, HumanKey) {
    widget_with(g, new_widget(title)).await
}

pub async fn widget_with(g: &GraphDb, e: NewEntity) -> (Uuid, HumanKey) {
    let id = e.id;
    let mut tx = widgets_tx(g, "alice").await;
    let key = g.graph.register_entity(&mut tx, e).await.unwrap();
    tx.commit().await.unwrap();
    (id, key)
}

/// Registers a gadget in its own committed transaction.
pub async fn gadget(g: &GraphDb, title: &str) -> (Uuid, HumanKey) {
    gadget_with(g, new_gadget(title)).await
}

pub async fn gadget_with(g: &GraphDb, e: NewEntity) -> (Uuid, HumanKey) {
    let id = e.id;
    let mut tx = gadgets_tx(g, "alice").await;
    let key = g.graph.register_entity(&mut tx, e).await.unwrap();
    tx.commit().await.unwrap();
    (id, key)
}

/// Registers an external `gx` entity in a committed gadgets transaction.
pub async fn external(g: &GraphDb, id_in_namespace: &str) -> Uuid {
    let id = Uuid::now_v7();
    let mut tx = gadgets_tx(g, "alice").await;
    g.graph
        .register_external(
            &mut tx,
            NewExternal {
                id,
                external: wrapt_core::refs::ExternalRef::new("gx", id_in_namespace).unwrap(),
                title: "Example account".into(),
                chip_state: None,
                acl: Acl::org(),
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}

/// Sets the state of an entity directly through the admin pool (`merged` needs `merged_into`).
pub async fn set_state(g: &GraphDb, id: Uuid, state: &str, merged_into: Option<Uuid>) {
    query("UPDATE graph.entity SET state = $2, merged_into = $3 WHERE id = $1")
        .bind(id)
        .bind(state)
        .bind(merged_into)
        .execute(g.test.admin())
        .await
        .unwrap();
}

pub async fn state_of(g: &GraphDb, id: Uuid) -> String {
    query_scalar("SELECT state FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(g.test.admin())
        .await
        .unwrap()
}

pub async fn link_count(g: &GraphDb) -> i64 {
    query_scalar("SELECT count(*) FROM graph.link")
        .fetch_one(g.test.admin())
        .await
        .unwrap()
}

/// Waits until some session of this database waits for a lock (`pg_stat_activity`), so a test
/// knows the call under test is blocked without sleeping a fixed time.
pub async fn wait_for_lock_waiter(admin: &PgPool) {
    wait_for_lock_waiters(admin, 1).await;
}

/// Waits until at least `n` sessions of this database wait for a lock at the same time.
pub async fn wait_for_lock_waiters(admin: &PgPool, n: i64) {
    for _ in 0..1000 {
        let waiting: i64 = query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(admin)
        .await
        .unwrap();
        if waiting >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("fewer than {n} sessions started waiting for a lock");
}

/// A `Db` with `n` connections, each running as `harness_app`, for tests that need more than the
/// four of `TestDb::db()` (plan section 6, "Concurrency tests").
pub fn big_db(g: &GraphDb, n: u32) -> Db {
    let pool = Db::pool_options(n, Duration::from_secs(30))
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::raw_sql("SET SESSION AUTHORIZATION harness_app")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_lazy_with(g.test.connect_options());
    Db::from_pool(pool, Duration::from_secs(10))
}

pub fn clone_graph(g: &GraphDb) -> Graph {
    g.graph.clone()
}

/// Inserts a link row directly through the admin pool (any kind and source, as the lifecycle
/// and merge tests need them) and returns its id.
pub async fn raw_link(
    g: &GraphDb,
    from: Uuid,
    to: Uuid,
    kind: &str,
    source: &str,
    anchor_key: &str,
) -> Uuid {
    let id = Uuid::now_v7();
    query(
        "INSERT INTO graph.link (id, from_id, to_id, kind, source, anchor_key, created_by, created_via) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, '{\"type\":\"system\"}')",
    )
    .bind(id)
    .bind(from)
    .bind(to)
    .bind(kind)
    .bind(source)
    .bind(anchor_key)
    .bind(super::user_id("alice").as_uuid())
    .execute(g.test.admin())
    .await
    .unwrap();
    id
}

/// Inserts an alias row directly.
pub async fn raw_alias(g: &GraphDb, alias: &str, entity: Uuid, reason: &str) {
    query("INSERT INTO graph.alias (alias, entity_id, reason) VALUES ($1, $2, $3)")
        .bind(alias)
        .bind(entity)
        .bind(reason)
        .execute(g.test.admin())
        .await
        .unwrap();
}

/// Inserts a user mention row directly.
pub async fn raw_user_mention(g: &GraphDb, entity: Uuid, user: Uuid, field: &str) {
    query("INSERT INTO graph.user_mention (entity_id, user_id, field) VALUES ($1, $2, $3)")
        .bind(entity)
        .bind(user)
        .bind(field)
        .execute(g.test.admin())
        .await
        .unwrap();
}

/// `(from, to, kind, source, anchor_key)` of every link, ordered, for set comparisons.
pub async fn link_tuples(g: &GraphDb) -> Vec<(Uuid, Uuid, String, String, String)> {
    sqlx::query_as(
        "SELECT from_id, to_id, kind, source, anchor_key FROM graph.link \
         ORDER BY from_id, to_id, kind, source, anchor_key",
    )
    .fetch_all(g.test.admin())
    .await
    .unwrap()
}
