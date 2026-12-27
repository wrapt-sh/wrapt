//! The owner group of a prefix across a two-release ownership move (ADR-0126 section 15, DR5a):
//! `PrefixSpec.previous_owner` lets graph start against, and keep writing, rows whose module is
//! the other member. Shaped like the real case: `crm` (fixture schema `fx_widgets`) owns `WG` and
//! names `directory` (`fx_gadgets`) as its previous owner; `GD` belongs to `directory` alone.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use support::write::{external, gadget, state_of, widget};
use support::{
    GADGETS, GD, GraphDb, RecordingSink, WG, WIDGETS, create_fixture_sequences, gadgets_tx,
    graph_tx, seed_users, user_ctx, widgets_tx,
};
use uuid::Uuid;
use wrapt_core::principal::DataClassSet;
use wrapt_db::Tx;
use wrapt_graph::{
    Acl, ChildSpec, EntityMetaPatch, Graph, GraphError, GraphRegistry, LinkKindSpec, ModuleGraph,
    NamespaceSpec, PrefixSpec, StartupProblem,
};
use wrapt_testkit::TestDb;

fn registry(previous_owner: Option<&'static str>) -> GraphRegistry {
    // The spec slice is `'static`; leaking one per test database is fine.
    let crm_prefixes: &'static [PrefixSpec] = Box::leak(Box::new([PrefixSpec {
        prefix: WG,
        module: "crm",
        entity_type: "widget",
        children: &[ChildSpec {
            kind: "part",
            route: "/widgets/{key}/parts/{number}",
        }],
        autodetect: true,
        route: "/widgets/{key}",
        previous_owner,
    }]));
    GraphRegistry::builder()
        .module(ModuleGraph {
            schema: WIDGETS,
            module: "crm",
            prefixes: crm_prefixes,
            namespaces: &[],
            link_kinds: &[LinkKindSpec {
                kind: "fx_blocks",
                label: "blocks",
                inverse_label: "blocked by",
                symmetric: false,
                allowed_from: Some(&["WG"]),
                allowed_to: Some(&["WG", "GD"]),
            }],
        })
        .module(ModuleGraph {
            schema: GADGETS,
            module: "directory",
            prefixes: &[PrefixSpec {
                prefix: GD,
                module: "directory",
                entity_type: "gadget",
                children: &[],
                autodetect: false,
                route: "/gadgets/{key}",
                previous_owner: None,
            }],
            namespaces: &[NamespaceSpec {
                namespace: "gx",
                entity_type: "gadget_account",
                route: "/gadgets/accounts/{id}",
            }],
            link_kinds: &[],
        })
        .build()
        .unwrap()
}

/// A database whose graph is `registry(previous_owner)`, synced.
async fn db(previous_owner: Option<&'static str>) -> GraphDb {
    let test = TestDb::new().await.unwrap();
    create_fixture_sequences(&test).await;
    seed_users(&test).await;
    let sink = Arc::new(RecordingSink::default());
    let graph = Graph::with_sink(registry(previous_owner), sink.clone());
    graph
        .sync_registry(test.db(), &user_ctx("alice"))
        .await
        .unwrap();
    GraphDb { test, graph, sink }
}

async fn admin(g: &GraphDb, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(g.test.admin())
        .await
        .unwrap();
}

/// The R2 flip of one prefix: the stored owner and every row of it move to `module`.
async fn flip(g: &GraphDb, prefix: &str, module: &str) {
    admin(
        g,
        &format!(
            "UPDATE graph.prefix SET module = '{module}' WHERE prefix = '{prefix}'; \
             UPDATE graph.entity SET module = '{module}' WHERE prefix = '{prefix}'"
        ),
    )
    .await;
}

async fn module_of(g: &GraphDb, id: Uuid) -> String {
    sqlx::query_scalar("SELECT module FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(g.test.admin())
        .await
        .unwrap()
}

async fn stored_owner(g: &GraphDb, prefix: &str) -> String {
    sqlx::query_scalar("SELECT module FROM graph.prefix WHERE prefix = $1")
        .bind(prefix)
        .fetch_one(g.test.admin())
        .await
        .unwrap()
}

/// Writes in a committed transaction as `member` (`crm` or `directory`).
async fn tx_of(g: &GraphDb, member: &str) -> Tx {
    match member {
        "crm" => widgets_tx(g, "alice").await,
        "directory" => gadgets_tx(g, "alice").await,
        _ => graph_tx(g, "alice").await,
    }
}

fn is_not_owner<T: std::fmt::Debug>(r: &Result<T, GraphError>) -> bool {
    matches!(r, Err(GraphError::NotOwner { .. }))
}

fn retitle(title: &str) -> EntityMetaPatch {
    EntityMetaPatch {
        title: Some(title.to_owned()),
        chip_state: None,
        acl: None,
    }
}

async fn problems(g: &GraphDb) -> Vec<StartupProblem> {
    match g
        .graph
        .check_database(g.test.db(), &user_ctx("alice"))
        .await
    {
        Ok(()) => Vec::new(),
        Err(e) => e.problems,
    }
}

#[tokio::test]
async fn startup_accepts_previous_owner() {
    let g = db(Some("directory")).await;
    flip(&g, "WG", "directory").await;
    // Both the registration and the read-only check accept the stored owner of the group...
    g.graph
        .sync_registry(g.test.db(), &user_ctx("alice"))
        .await
        .unwrap();
    assert_eq!(problems(&g).await, vec![]);
    // ...and neither rewrites it.
    assert_eq!(stored_owner(&g, "WG").await, "directory");
    // The module itself is accepted too (the stored row of today).
    flip(&g, "WG", "crm").await;
    g.graph
        .sync_registry(g.test.db(), &user_ctx("alice"))
        .await
        .unwrap();
    assert_eq!(problems(&g).await, vec![]);
    assert_eq!(stored_owner(&g, "WG").await, "crm");
}

#[tokio::test]
async fn startup_still_refuses_unknown_owner() {
    // Stored `directory` without a previous owner is refused as before.
    let g = db(None).await;
    flip(&g, "WG", "directory").await;
    let err = g
        .graph
        .sync_registry(g.test.db(), &user_ctx("alice"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::Registry(_)), "{err:?}");
    assert!(
        matches!(&problems(&g).await[..], [StartupProblem::PrefixOwnedByOther { stored, .. }] if stored == "directory")
    );
    // A stored owner that is neither member is refused even with a previous owner.
    let g = db(Some("directory")).await;
    flip(&g, "WG", "intruder").await;
    assert!(
        g.graph
            .sync_registry(g.test.db(), &user_ctx("alice"))
            .await
            .is_err()
    );
    assert!(
        matches!(&problems(&g).await[..], [StartupProblem::PrefixOwnedByOther { stored, .. }] if stored == "intruder")
    );
}

/// A `WG` entity of module `crm` and one flipped to `directory`.
async fn pair(g: &GraphDb) -> (Uuid, Uuid) {
    let (a, _) = widget(g, "R1 made").await;
    let (b, _) = widget(g, "R2 owned").await;
    admin(
        g,
        &format!("UPDATE graph.entity SET module = 'directory' WHERE id = '{b}'"),
    )
    .await;
    (a, b)
}

#[tokio::test]
async fn owner_group_allows_lifecycle_writes() {
    let g = db(Some("directory")).await;
    for member in ["crm", "directory"] {
        let (a, b) = pair(&g).await;
        for id in [a, b] {
            // update / title
            let mut tx = tx_of(&g, member).await;
            g.graph
                .update_entity(&mut tx, id, retitle("Renamed"))
                .await
                .unwrap();
            // class / ACL change
            g.graph
                .set_acl(&mut tx, id, &Acl::org(), DataClassSet::default())
                .await
                .unwrap();
            // trash, restore
            g.graph.delete(&mut tx, id).await.unwrap();
            g.graph.restore(&mut tx, id).await.unwrap();
            tx.commit().await.unwrap();
            assert_eq!(state_of(&g, id).await, "active");
        }
        // link write from the row (the row of the other member as the endpoint, too)
        let (target, _) = gadget(&g, "Target").await;
        for id in [a, b] {
            let mut tx = tx_of(&g, member).await;
            g.graph
                .set_fk_link(&mut tx, id, Some(target), "about", "subject")
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        // merge across the two members' rows, in both directions
        let mut tx = tx_of(&g, member).await;
        let out = g.graph.merge(&mut tx, a, b).await;
        out.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(state_of(&g, a).await, "merged");
        let (c, d) = pair(&g).await;
        let mut tx = tx_of(&g, member).await;
        g.graph.merge(&mut tx, d, c).await.unwrap();
        tx.commit().await.unwrap();
        // erase
        for id in [a, b, c, d] {
            let mut tx = tx_of(&g, member).await;
            g.graph.erase(&mut tx, id).await.unwrap();
            tx.commit().await.unwrap();
            assert_eq!(state_of(&g, id).await, "erased");
        }
    }
    // The stored module of a row is never rewritten by a write.
    let (_, b) = pair(&g).await;
    let mut tx = tx_of(&g, "crm").await;
    g.graph
        .update_entity(&mut tx, b, retitle("Again"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(module_of(&g, b).await, "directory");
}

/// Retitles `id` in its own transaction as `member` (committed on success, dropped on failure).
async fn rename(g: &GraphDb, member: &str, id: Uuid, title: &str) -> Result<(), GraphError> {
    let mut tx = tx_of(g, member).await;
    g.graph.update_entity(&mut tx, id, retitle(title)).await?;
    tx.commit().await.unwrap();
    Ok(())
}

#[tokio::test]
async fn owner_group_does_not_leak_to_other_prefixes() {
    let g = db(Some("directory")).await;
    // GD has no previous owner: a row of a foreign module, or a foreign caller, is refused.
    let (gd, _) = gadget(&g, "Gadget").await;
    admin(
        &g,
        &format!("UPDATE graph.entity SET module = 'crm' WHERE id = '{gd}'"),
    )
    .await;
    for member in ["crm", "directory"] {
        let r = rename(&g, member, gd, "No").await;
        assert!(is_not_owner(&r), "{member}: {r:?}");
    }
    admin(
        &g,
        &format!("UPDATE graph.entity SET module = 'directory' WHERE id = '{gd}'"),
    )
    .await;
    let r = rename(&g, "crm", gd, "No").await;
    assert!(is_not_owner(&r), "{r:?}");
    rename(&g, "directory", gd, "Yes").await.unwrap();

    // A third module is refused on a grouped prefix: as the row's module and as the caller.
    let (w, _) = widget(&g, "Widget").await;
    admin(
        &g,
        &format!("UPDATE graph.entity SET module = 'intruder' WHERE id = '{w}'"),
    )
    .await;
    for member in ["crm", "directory"] {
        let r = rename(&g, member, w, "No").await;
        assert!(is_not_owner(&r), "{member}: {r:?}");
    }
    let (w2, _) = widget(&g, "Widget 2").await;
    admin(
        &g,
        &format!("UPDATE graph.entity SET module = 'directory' WHERE id = '{w2}'"),
    )
    .await;
    let r = rename(&g, "graph", w2, "No").await;
    assert!(is_not_owner(&r), "{r:?}");
    let mut tx = tx_of(&g, "graph").await;
    let r = g.graph.erase(&mut tx, w2).await;
    assert!(is_not_owner(&r), "{r:?}");
    drop(tx);

    // A namespace entity is unaffected: only its own module's schema writes it.
    let x = external(&g, "acct_1").await;
    let r = rename(&g, "crm", x, "No").await;
    assert!(is_not_owner(&r), "{r:?}");
    rename(&g, "directory", x, "Yes").await.unwrap();

    // Without a previous owner, WG stays crm-only even when a row says `directory`.
    let g = db(None).await;
    let (w, _) = widget(&g, "Widget").await;
    admin(
        &g,
        &format!("UPDATE graph.entity SET module = 'directory' WHERE id = '{w}'"),
    )
    .await;
    for member in ["crm", "directory"] {
        let r = rename(&g, member, w, "No").await;
        assert!(is_not_owner(&r), "{member}: {r:?}");
    }
}
