//! A plugin with a database login of its own runs the graph's code with no right on a shared
//! table. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use sqlx::postgres::PgPoolOptions;
use sqlx::{query, query_scalar, raw_sql};
use uuid::Uuid;
use wrapt_core::principal::{DataClassSet, Principal, Role};
use wrapt_db::{Db, Tx};
use wrapt_graph::{
    Access, Acl, Graph, GraphError, LinkKey, LinkSource, NewChild, NewEntity, NewLink,
};
use wrapt_plugin_db::plugins::{KeyPrefix, PluginRights, grant_roles, register};

use crate::plugin_reads::{answers, own_registry};
use crate::support::write::{new_gadget, restricted, wait_for_lock_waiter, widget};
use crate::support::{GADGETS, GD, GraphDb, outbox_db, principal, user_ctx, user_id, widgets_tx};

const LOGIN: &str = "harness_fx_gadgets";

/// The gadgets as a plugin of its own. The widgets stand for the loops of Wrapt, their parts for
/// the runs of a loop.
pub(crate) async fn plugin() -> (GraphDb, Db) {
    let (g, _) = outbox_db().await;
    let mut tx = g.test.admin().begin().await.unwrap();
    grant_roles(&mut tx, LOGIN, LOGIN).await.unwrap();
    let rights = PluginRights {
        id: "gadgets".to_owned(),
        login: Some(LOGIN.to_owned()),
        foundation: false,
        modules: vec!["gadgets".to_owned()],
        prefixes: vec![KeyPrefix {
            prefix: GD,
            module: "gadgets".to_owned(),
            entity_type: "gadget".to_owned(),
            children: vec![],
            autodetect: false,
        }],
        namespaces: vec!["gx".to_owned()],
        link_kinds: vec![],
        shared_link_kinds: vec!["created_from".to_owned()],
        events: vec![],
        jobs: vec![],
        queues: vec![],
    };
    register(&mut tx, &rights, &["graph", "identity", "widgets"])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(3)
        .after_connect(|conn, _| {
            Box::pin(async move {
                raw_sql("SET SESSION AUTHORIZATION harness_fx_gadgets")
                    .execute(conn)
                    .await
                    .map(|_| ())
            })
        })
        .connect_lazy_with((*g.test.admin().connect_options()).clone());
    let db = Db::from_pool(pool, Duration::from_secs(20));
    (g, db)
}

async fn tx(db: &Db) -> Tx {
    Tx::begin(db, GADGETS, &user_ctx("alice")).await.unwrap()
}

fn alice() -> Principal {
    principal(Role::Member, &[user_id("alice").as_uuid()], &[])
}

pub(crate) async fn run(g: &GraphDb, title: &str, acl: Acl) -> Uuid {
    let (parent, _) = widget(g, title).await;
    let id = Uuid::now_v7();
    let mut tx = widgets_tx(g, "alice").await;
    g.graph
        .register_child(
            &mut tx,
            NewChild {
                id,
                parent,
                kind: "part".into(),
                title: format!("{title}, run 1"),
                chip_state: None,
                acl,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}

fn from_run(from: Uuid, to: Uuid) -> NewLink {
    NewLink {
        from,
        to,
        kind: "created_from".into(),
        source: LinkSource::User,
        anchor: None,
    }
}

async fn gadget_from(
    graph: &Graph,
    db: &Db,
    gadget: NewEntity,
    source: Uuid,
) -> Result<(), GraphError> {
    let mut tx = tx(db).await;
    let id = gadget.id;
    graph.register_entity(&mut tx, gadget).await?;
    graph
        .link(&mut tx, Access::Viewer(&alice()), from_run(id, source))
        .await?;
    tx.commit().await.unwrap();
    Ok(())
}

#[tokio::test]
async fn a_record_and_its_link_to_a_run_are_one_transaction() {
    let (g, db) = plugin().await;
    let open = run(&g, "Digest", Acl::org()).await;
    let hidden = run(&g, "Payroll", restricted(&[user_id("bob").as_uuid()], None)).await;

    let made = new_gadget("Follow up");
    let id = made.id;
    gadget_from(&g.graph, &db, made, open).await.unwrap();
    let (kind, to): (String, Uuid) =
        sqlx::query_as("SELECT kind, to_id FROM graph.link WHERE from_id = $1")
            .bind(id)
            .fetch_one(g.test.admin())
            .await
            .unwrap();
    assert_eq!((kind.as_str(), to), ("created_from", open));
    let event: serde_json::Value =
        query_scalar("SELECT payload FROM events.outbox WHERE type = 'graph.link.created'")
            .fetch_one(g.test.admin())
            .await
            .unwrap();
    assert_eq!(event["from"]["ref"], "GD-1");
    assert_eq!(event["to"]["id"], open.to_string());

    // A run the caller may not read looks like one that does not exist, and nothing stays.
    for source in [hidden, Uuid::now_v7()] {
        let refused = gadget_from(&g.graph, &db, new_gadget("No"), source).await;
        assert!(matches!(refused, Err(GraphError::NotFound)), "{refused:?}");
    }
    let count: i64 = query_scalar("SELECT count(*) FROM graph.entity WHERE prefix = 'GD'")
        .fetch_one(g.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn the_run_cannot_change_until_the_link_is_saved() {
    let (g, db) = plugin().await;
    let source = run(&g, "Digest", Acl::org()).await;
    let mut held = tx(&db).await;
    let made = new_gadget("Follow up");
    let id = made.id;
    g.graph.register_entity(&mut held, made).await.unwrap();
    g.graph
        .link(&mut held, Access::Viewer(&alice()), from_run(id, source))
        .await
        .unwrap();
    let (graph, core) = (g.graph.clone(), widgets_tx(&g, "alice").await);
    let archive = tokio::spawn(async move {
        let mut core = core;
        graph.archive(&mut core, source).await.unwrap();
        core.commit().await.unwrap();
    });
    wait_for_lock_waiter(g.test.admin()).await;
    assert!(!archive.is_finished());
    held.commit().await.unwrap();
    archive.await.unwrap();
}

#[tokio::test]
async fn the_life_of_a_record_needs_no_right_on_a_table() {
    let (g, db) = plugin().await;
    let graph = Graph::of_plugin(own_registry(), answers(|_| Ok(None)));
    let (foreign, _) = widget(&g, "Loop").await;
    let mut t = tx(&db).await;
    let (a, b) = (new_gadget("One"), new_gadget("Two"));
    let (one, two) = (a.id, b.id);
    let only_alice = restricted(&[user_id("alice").as_uuid()], None);
    graph.register_entity(&mut t, a).await.unwrap();
    graph.register_entity(&mut t, b).await.unwrap();
    graph
        .set_acl(&mut t, one, &only_alice, DataClassSet::default())
        .await
        .unwrap();
    graph
        .sync_user_mentions(&mut t, two, "body", &[user_id("bob")])
        .await
        .unwrap();
    assert!(
        graph
            .link(&mut t, Access::System, from_run(one, foreign))
            .await
            .unwrap()
    );
    let visible = graph
        .filter_visible(&mut t, &alice(), &[one, two, foreign])
        .await
        .unwrap();
    assert_eq!(visible.len(), 3);
    let projects = graph.projects_of(&mut t, &[one, foreign]).await.unwrap();
    assert_eq!(projects.len(), 2);
    assert!(
        graph
            .entity_acl(&mut t, &alice(), &[foreign])
            .await
            .unwrap()
            .contains_key(&foreign)
    );
    let link = LinkKey {
        from: one,
        to: foreign,
        kind: "created_from".into(),
        source: LinkSource::User,
        anchor: None,
    };
    assert!(graph.unlink(&mut t, Access::System, link).await.unwrap());
    graph.archive(&mut t, one).await.unwrap();
    graph.merge(&mut t, one, two).await.unwrap();
    t.commit().await.unwrap();
    // Everybody else hears of it, as from a module in the server.
    let told: Vec<String> = query_scalar(
        "SELECT DISTINCT type FROM events.outbox WHERE actor->>'user_id' = $1 ORDER BY 1",
    )
    .bind(user_id("alice").to_string())
    .fetch_all(g.test.admin())
    .await
    .unwrap();
    for event in [
        "graph.entity.acl_changed",
        "graph.entity.merged",
        "graph.link.created",
        "graph.link.deleted",
        "graph.user.mentioned",
    ] {
        assert!(told.iter().any(|t| t == event), "{event}: {told:?}");
    }

    // Not the record of somebody else, and no table.
    let mut t = tx(&db).await;
    assert!(graph.archive(&mut t, foreign).await.is_err());
    drop(t);
    for table in ["graph.entity", "graph.link", "events.outbox", "jobs.job"] {
        let mut t = tx(&db).await;
        let read = query(sqlx::AssertSqlSafe(format!("SELECT 1 FROM {table}")))
            .execute(&mut *t)
            .await
            .unwrap_err();
        assert_eq!(
            read.as_database_error().unwrap().code().unwrap(),
            "42501",
            "{table}"
        );
    }
}
