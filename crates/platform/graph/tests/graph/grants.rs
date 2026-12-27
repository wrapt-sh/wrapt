//! Grants coverage (plan T16, D4): every write and read path of the crate runs in fixture-role
//! transactions only, so `grants.toml` is proven sufficient, and the roles hold nothing more than
//! they need. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::{Postgres, QueryBuilder, query, query_scalar};
use support::write::{new_gadget, new_widget};
use support::{gadgets_tx, graph_db, principal, user_id, widgets_tx};
use uuid::Uuid;
use wrapt_core::principal::{Principal, Role};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_graph::sql;
use wrapt_graph::{
    Access, Acl, AliasReason, EntityMetaPatch, LinkDirection, LinkKey, LinkSource, LinksQuery,
    NewChild, NewEntity, NewExternal, NewLink,
};

fn viewer() -> Principal {
    principal(Role::Member, &[user_id("alice").as_uuid()], &[])
}

fn r(s: &str) -> Ref {
    s.parse().unwrap()
}

/// Gadgets: register, externals, aliases, merge. Widgets: everything else, including links to
/// the gadgets. No other role is used after `graph_db()` has synced the registry at startup.
#[tokio::test]
async fn every_path_runs_with_the_derived_grants_only() {
    let g = graph_db().await;
    let access = viewer();
    let (w1, w2, g1, g2, g3, ext) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );

    // gadgets: register, external, alias
    let mut tx = gadgets_tx(&g, "alice").await;
    for id in [g1, g2, g3] {
        g.graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    ..new_gadget("Gadget")
                },
            )
            .await
            .unwrap();
    }
    g.graph
        .register_external(
            &mut tx,
            NewExternal {
                id: ext,
                external: ExternalRef::new("gx", "acct_1").unwrap(),
                title: "Account".into(),
                chip_state: None,
                acl: Acl::org(),
            },
        )
        .await
        .unwrap();
    g.graph
        .add_alias(&mut tx, "ENG-7".parse().unwrap(), g3, AliasReason::Imported)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    // widgets: register, child, update, links, mentions, resolve, links listing, linked_to
    let mut tx = widgets_tx(&g, "alice").await;
    for id in [w1, w2] {
        g.graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    ..new_widget("Widget")
                },
            )
            .await
            .unwrap();
    }
    g.graph.allocate_key(&mut tx, support::WG).await.unwrap();
    g.graph
        .register_child(
            &mut tx,
            NewChild {
                id: Uuid::now_v7(),
                parent: w1,
                kind: "part".into(),
                title: "Bolt".into(),
                chip_state: None,
                acl: Acl::org(),
            },
        )
        .await
        .unwrap();
    g.graph
        .update_entity(
            &mut tx,
            w1,
            EntityMetaPatch {
                title: Some("Widget one".into()),
                chip_state: Some(Some("open".into())),
                acl: Some(Acl::org()),
            },
        )
        .await
        .unwrap();
    let blocks = NewLink {
        from: w1,
        to: g1,
        kind: "fx_blocks".into(),
        source: LinkSource::User,
        anchor: None,
    };
    assert!(
        g.graph
            .link(&mut tx, Access::Viewer(&access), blocks.clone())
            .await
            .unwrap()
    );
    let relates = NewLink {
        from: w1,
        to: w2,
        kind: "relates_to".into(),
        source: LinkSource::System,
        anchor: None,
    };
    g.graph
        .link(&mut tx, Access::System, relates.clone())
        .await
        .unwrap();
    g.graph
        .set_fk_link(&mut tx, w1, Some(g2), "fx_blocks", "owner")
        .await
        .unwrap();
    let diff = g
        .graph
        .sync_mentions_in_markdown(
            &mut tx,
            Access::Viewer(&access),
            w1,
            "body",
            "See WG-2, [[GD-3]] and [[gx:acct_1]]",
        )
        .await
        .unwrap();
    assert_eq!(diff.added, 3);
    g.graph
        .sync_user_mentions(&mut tx, w1, "body", &[user_id("dave")])
        .await
        .unwrap();

    let refs = [
        r("WG-1"),
        r("GD-1"),
        r("WG-1/part-1"),
        r("gx:acct_1"),
        r("ENG-7"),
    ];
    let resolved = g.graph.resolve(&mut tx, &access, &refs).await.unwrap();
    assert!(resolved.iter().all(|x| x.id.is_some()), "{resolved:#?}");
    g.graph
        .resolve_one(&mut tx, &access, &refs[0])
        .await
        .unwrap();
    let page = g
        .graph
        .links(&mut tx, &access, w1, &LinksQuery::default())
        .await
        .unwrap();
    assert!(page.items.len() >= 5, "{page:#?}");

    let mut qb = QueryBuilder::<Postgres>::new("SELECT w.id FROM fx_widgets.widget w WHERE ");
    sql::linked_to(
        &mut qb,
        g.graph.registry(),
        "w.id",
        "fx_blocks",
        g1,
        LinkDirection::Out,
    )
    .unwrap();
    qb.build_query_scalar::<Uuid>()
        .fetch_all(&mut *tx)
        .await
        .unwrap();

    assert!(
        g.graph
            .unlink(
                &mut tx,
                Access::System,
                LinkKey {
                    from: blocks.from,
                    to: blocks.to,
                    kind: blocks.kind,
                    source: blocks.source,
                    anchor: None,
                }
            )
            .await
            .unwrap()
    );
    let relation: Uuid = query_scalar("SELECT id FROM graph.link WHERE kind = 'relates_to'")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert!(
        g.graph
            .unlink_by_id(&mut tx, Access::System, relation)
            .await
            .unwrap()
    );
    g.graph.archive(&mut tx, w2).await.unwrap();
    g.graph.restore(&mut tx, w2).await.unwrap();
    tx.commit().await.unwrap();

    // gadgets: merge, then delete, purge and erase
    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph.merge(&mut tx, g2, g1).await.unwrap();
    g.graph.delete(&mut tx, g3).await.unwrap();
    g.graph.purge(&mut tx, g3).await.unwrap();
    g.graph.erase(&mut tx, ext).await.unwrap();
    tx.commit().await.unwrap();

    // widgets: lifecycle of their own
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph.delete(&mut tx, w2).await.unwrap();
    g.graph.purge(&mut tx, w2).await.unwrap();
    g.graph.erase(&mut tx, w1).await.unwrap();
    tx.commit().await.unwrap();

    let states: Vec<(String,)> = sqlx::query_as("SELECT state FROM graph.entity ORDER BY state")
        .fetch_all(g.test.admin())
        .await
        .unwrap();
    let states: Vec<&str> = states.iter().map(|s| s.0.as_str()).collect();
    for expected in ["active", "merged", "purged", "erased"] {
        assert!(
            states.contains(&expected),
            "{expected} missing in {states:?}"
        );
    }
}

/// The SQLSTATE of a failed statement.
fn sqlstate(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|e| e.code().map(std::borrow::Cow::into_owned))
}

#[tokio::test]
async fn module_roles_cannot_delete_entities_or_change_the_prefix_registry() {
    let g = graph_db().await;
    support::write::gadget(&g, "Gadget").await;
    let id: Uuid = query_scalar("SELECT id FROM graph.entity LIMIT 1")
        .fetch_one(g.test.admin())
        .await
        .unwrap();

    for name in ["gadgets", "widgets"] {
        let statements = [
            ("DELETE FROM graph.entity WHERE id = $1", Some(id)),
            ("UPDATE graph.prefix SET autodetect = NOT autodetect", None),
            (
                "INSERT INTO graph.prefix (prefix, module, entity_type, autodetect) \
                 VALUES ('ZZ', 'x', 'x', false)",
                None,
            ),
        ];
        for (sql, bind) in statements {
            let mut tx = if name == "gadgets" {
                gadgets_tx(&g, "alice").await
            } else {
                widgets_tx(&g, "alice").await
            };
            let mut q = query(sql);
            if let Some(id) = bind {
                q = q.bind(id);
            }
            let err = q.execute(&mut *tx).await.unwrap_err();
            assert_eq!(
                sqlstate(&err).as_deref(),
                Some("42501"),
                "{name}: {sql}: {err}"
            );
            tx.rollback().await.unwrap();
        }
    }
}
