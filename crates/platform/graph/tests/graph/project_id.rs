//! `graph.entity.project_id` (ADR-0112, PJ1a T5): registration with and without a project,
//! children inheriting it, the batched backfill, and the frozen statements of the previous
//! binary (N-1) against the new schema. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::query_scalar;
use support::write::{external, gadget, new_widget, widget};
use support::{GraphDb, graph_db, user_ctx, widgets_tx};
use uuid::Uuid;
use wrapt_graph::{Acl, NewChild, SCHEMA};

const HALCYON: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a01);
const DEFAULT: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0d01);

/// A graph database with the two projects the tests name: `graph.entity.project_id` has a foreign
/// key to the registry (`entity_project_fk`).
async fn seeded() -> GraphDb {
    let g = graph_db().await;
    for (id, slug) in [(HALCYON, "halcyon"), (DEFAULT, "default-copy")] {
        sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(slug)
            .execute(g.test.admin())
            .await
            .unwrap();
    }
    g
}

async fn project_of(g: &GraphDb, id: Uuid) -> Option<Uuid> {
    query_scalar("SELECT project_id FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(g.test.admin())
        .await
        .unwrap()
}

/// Row count and a hash over every key column: they must not change in a backfill.
async fn fingerprint(g: &GraphDb) -> (i64, String) {
    let n: i64 = query_scalar("SELECT count(*) FROM graph.entity")
        .fetch_one(g.test.admin())
        .await
        .unwrap();
    let h: String = query_scalar(
        "SELECT md5(coalesce(string_agg(concat_ws('|', id, prefix, number, external_key, \
         parent_id, child_kind, child_number, module, title, state), ',' ORDER BY id), '')) \
         FROM graph.entity",
    )
    .fetch_one(g.test.admin())
    .await
    .unwrap();
    (n, h)
}

#[tokio::test]
async fn project_id_is_nullable_indexed_and_unset_by_plain_registration() {
    let g = seeded().await;
    let (id, _) = widget(&g, "Plain").await;
    assert_eq!(
        project_of(&g, id).await,
        None,
        "a null project is read as Default until the contract step"
    );
    let nullable: String = query_scalar(
        "SELECT is_nullable FROM information_schema.columns \
         WHERE table_schema = 'graph' AND table_name = 'entity' AND column_name = 'project_id'",
    )
    .fetch_one(g.test.admin())
    .await
    .unwrap();
    assert_eq!(nullable, "YES");
    let indexed: i64 = query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'graph' \
         AND tablename = 'entity' AND indexdef LIKE '%(project_id)%'",
    )
    .fetch_one(g.test.admin())
    .await
    .unwrap();
    assert_eq!(indexed, 1);
}

#[tokio::test]
async fn registration_in_a_project_stores_it_and_children_inherit_it() {
    let g = seeded().await;
    let e = new_widget("Halcyon widget");
    let id = e.id;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .register_entity_in_project(&mut tx, e, Some(HALCYON))
        .await
        .unwrap();
    let child = NewChild {
        id: Uuid::now_v7(),
        parent: id,
        kind: "part".into(),
        title: "Left wing".into(),
        chip_state: None,
        acl: Acl::org(),
    };
    let child_id = child.id;
    g.graph.register_child(&mut tx, child).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(project_of(&g, id).await, Some(HALCYON));
    assert_eq!(project_of(&g, child_id).await, Some(HALCYON));

    let ext = external(&g, "acct_1").await;
    assert_eq!(project_of(&g, ext).await, None, "externals have no project");
}

#[tokio::test]
async fn backfill_sets_null_rows_in_batches_idempotently_and_keeps_keys() {
    let g = seeded().await;
    let mut ids = Vec::new();
    for i in 0..7 {
        ids.push(widget(&g, &format!("W {i}")).await.0);
    }
    let (gid, _) = gadget(&g, "Gadget").await;
    let e = new_widget("Already homed");
    let homed = e.id;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .register_entity_in_project(&mut tx, e, Some(HALCYON))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let before = fingerprint(&g).await;
    let cx = user_ctx("alice");
    // limited to the widgets module, three rows at a time
    let n = g
        .graph
        .backfill_project(
            g.test.db(),
            SCHEMA,
            &cx,
            DEFAULT,
            &["widgets".to_owned()],
            3,
        )
        .await
        .unwrap();
    assert_eq!(n, 7);
    assert_eq!(project_of(&g, gid).await, None, "other modules untouched");
    assert_eq!(
        project_of(&g, homed).await,
        Some(HALCYON),
        "never rewritten"
    );
    for id in &ids {
        assert_eq!(project_of(&g, *id).await, Some(DEFAULT));
    }
    // idempotent
    let n = g
        .graph
        .backfill_project(
            g.test.db(),
            SCHEMA,
            &cx,
            DEFAULT,
            &["widgets".to_owned()],
            3,
        )
        .await
        .unwrap();
    assert_eq!(n, 0);
    // resumable: the rest, all modules, default batch size
    let n = g
        .graph
        .backfill_project(g.test.db(), SCHEMA, &cx, DEFAULT, &[], 0)
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(project_of(&g, gid).await, Some(DEFAULT));
    assert_eq!(
        fingerprint(&g).await,
        before,
        "counts and key hashes are unchanged"
    );
}

#[tokio::test]
async fn count_unscoped_counts_the_entities_with_no_project() {
    let g = seeded().await;
    let cx = user_ctx("alice");
    assert_eq!(g.graph.count_unscoped(g.test.db(), &cx).await.unwrap(), 0);
    for i in 0..3 {
        widget(&g, &format!("W {i}")).await;
    }
    assert_eq!(g.graph.count_unscoped(g.test.db(), &cx).await.unwrap(), 3);
    g.graph
        .backfill_project(g.test.db(), SCHEMA, &cx, DEFAULT, &[], 0)
        .await
        .unwrap();
    assert_eq!(g.graph.count_unscoped(g.test.db(), &cx).await.unwrap(), 0);
}

#[tokio::test]
async fn backfill_resumes_after_a_partial_run() {
    let g = seeded().await;
    for i in 0..5 {
        widget(&g, &format!("W {i}")).await;
    }
    // simulate a run that stopped after two rows
    sqlx::query("UPDATE graph.entity SET project_id = $1 WHERE id IN (SELECT id FROM graph.entity ORDER BY id LIMIT 2)")
        .bind(DEFAULT)
        .execute(g.test.admin())
    .await
    .unwrap();
    let n = g
        .graph
        .backfill_project(g.test.db(), SCHEMA, &user_ctx("alice"), DEFAULT, &[], 2)
        .await
        .unwrap();
    assert_eq!(n, 3);
}

/// The exact statements of the previous binary (N-1) for the graph registry, frozen: they must
/// keep working against the schema this change produces (ADR-0003 expand and contract; plan
/// decision 4). Do not edit these strings to fit a later schema.
mod frozen_n1 {
    pub const REGISTER_ENTITY: &str = "INSERT INTO graph.entity (id, prefix, number, module, \
         entity_type, title, chip_state, visibility, acl_principals, data_class, data_classes) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)";
    pub const REGISTER_CHILD: &str = "INSERT INTO graph.entity (id, prefix, parent_id, child_kind, \
         child_number, module, entity_type, title, chip_state, visibility, acl_principals, \
         data_class, data_classes) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)";
    pub const REGISTER_EXTERNAL: &str = "INSERT INTO graph.entity (id, external_key, module, \
         entity_type, title, chip_state, visibility, acl_principals, data_class, data_classes) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)";
}

#[tokio::test]
async fn frozen_n1_registry_inserts_still_work_and_leave_project_null() {
    let g = seeded().await;
    let (parent, _) = widget(&g, "Parent").await;
    let pool = g.test.admin();
    let acl: Vec<Uuid> = Vec::new();
    let id = Uuid::now_v7();
    sqlx::query(frozen_n1::REGISTER_ENTITY)
        .bind(id)
        .bind("WG")
        .bind(900_i64)
        .bind("widgets")
        .bind("widget")
        .bind("Old binary")
        .bind(None::<String>)
        .bind("org")
        .bind(&acl)
        .bind(None::<String>)
        .bind(Vec::<String>::new())
        .execute(pool)
        .await
        .unwrap();
    let child = Uuid::now_v7();
    sqlx::query(frozen_n1::REGISTER_CHILD)
        .bind(child)
        .bind("WG")
        .bind(parent)
        .bind("part")
        .bind(77_i64)
        .bind("widgets")
        .bind("widget_part")
        .bind("Old child")
        .bind(None::<String>)
        .bind("org")
        .bind(&acl)
        .bind(None::<String>)
        .bind(Vec::<String>::new())
        .execute(pool)
        .await
        .unwrap();
    let ext = Uuid::now_v7();
    sqlx::query(frozen_n1::REGISTER_EXTERNAL)
        .bind(ext)
        .bind("gx:acct_old")
        .bind("gadgets")
        .bind("gadget_account")
        .bind("Old external")
        .bind(None::<String>)
        .bind("org")
        .bind(&acl)
        .bind(None::<String>)
        .bind(Vec::<String>::new())
        .execute(pool)
        .await
        .unwrap();
    for e in [id, child, ext] {
        assert_eq!(project_of(&g, e).await, None);
    }
}

#[tokio::test]
async fn an_external_entity_is_registered_in_its_project() {
    let g = seeded().await;
    let id = Uuid::now_v7();
    let mut tx = support::gadgets_tx(&g, "alice").await;
    g.graph
        .register_external_in_project(
            &mut tx,
            wrapt_graph::NewExternal {
                id,
                external: wrapt_core::refs::ExternalRef::new("gx", "acct_p").unwrap(),
                title: "Example account".into(),
                chip_state: None,
                acl: Acl::org(),
            },
            Some(HALCYON),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(project_of(&g, id).await, Some(HALCYON));
    // `None` is the plain registration.
    let plain = external(&g, "acct_q").await;
    assert_eq!(project_of(&g, plain).await, None);
}

#[tokio::test]
async fn set_project_moves_entities_and_their_children_and_leaves_the_rest() {
    let g = seeded().await;
    let e = new_widget("Movable");
    let id = e.id;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .register_entity_in_project(&mut tx, e, Some(HALCYON))
        .await
        .unwrap();
    let child = NewChild {
        id: Uuid::now_v7(),
        parent: id,
        kind: "part".into(),
        title: "Left wing".into(),
        chip_state: None,
        acl: Acl::org(),
    };
    let child_id = child.id;
    g.graph.register_child(&mut tx, child).await.unwrap();
    tx.commit().await.unwrap();
    let (stay, _) = widget(&g, "Stays").await;
    let before = fingerprint(&g).await;

    let mut tx = widgets_tx(&g, "alice").await;
    assert_eq!(
        g.graph.set_project(&mut tx, &[id], DEFAULT).await.unwrap(),
        2
    );
    // already there: nothing is written
    assert_eq!(
        g.graph.set_project(&mut tx, &[id], DEFAULT).await.unwrap(),
        0
    );
    tx.commit().await.unwrap();
    assert_eq!(project_of(&g, id).await, Some(DEFAULT));
    assert_eq!(project_of(&g, child_id).await, Some(DEFAULT));
    assert_eq!(project_of(&g, stay).await, None);
    assert_eq!(
        fingerprint(&g).await,
        before,
        "keys and titles do not change"
    );

    // a module may move only its own entities, and an unknown id is not found
    let (other, _) = gadget(&g, "Gadget").await;
    let mut tx = widgets_tx(&g, "alice").await;
    assert!(matches!(
        g.graph.set_project(&mut tx, &[other], HALCYON).await,
        Err(wrapt_graph::GraphError::NotOwner { .. })
    ));
    tx.rollback().await.unwrap();
    let mut tx = widgets_tx(&g, "alice").await;
    assert!(matches!(
        g.graph
            .set_project(&mut tx, &[Uuid::now_v7()], HALCYON)
            .await,
        Err(wrapt_graph::GraphError::NotFound)
    ));
}

/// An entity row of `module` with no project, as a retired module left it (ADR-0003).
async fn orphan(g: &GraphDb, number: i32, module: &str) -> Uuid {
    sqlx::query(
        "INSERT INTO graph.prefix VALUES ('SMP', 'samples', 'sample', false, '{}') ON CONFLICT DO NOTHING",
    )
    .execute(g.test.admin())
    .await
    .unwrap();
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
         VALUES ($1, 'SMP', $2, $3, 'sample', 'Fictional leftover', 'org')",
    )
    .bind(id)
    .bind(number)
    .bind(module)
    .execute(g.test.admin())
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn the_entities_of_a_retired_module_take_the_project_and_nothing_else_does() {
    let g = seeded().await;
    let cx = user_ctx("alice");
    let (live, _) = widget(&g, "A live module's row").await;
    let retired = orphan(&g, 1, "samples").await;
    let workspace = orphan(&g, 2, "identity").await;
    assert_eq!(g.graph.count_unscoped(g.test.db(), &cx).await.unwrap(), 3);

    let n = g
        .graph
        .backfill_retired_project(g.test.db(), &cx, DEFAULT)
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(project_of(&g, retired).await, Some(DEFAULT));
    assert_eq!(
        project_of(&g, live).await,
        None,
        "a live module's row waits for its own backfill"
    );
    assert_eq!(
        project_of(&g, workspace).await,
        None,
        "workspace-level rows stay unscoped"
    );
    // Idempotent: nothing left to stamp, and a stamped row is never rewritten.
    let again = g
        .graph
        .backfill_retired_project(g.test.db(), &cx, HALCYON)
        .await
        .unwrap();
    assert_eq!(again, 0);
    assert_eq!(project_of(&g, retired).await, Some(DEFAULT));
}
