//! `sync_registry` (plan D3, T6). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{GraphDb, fixture_registry, graph_db, user_ctx};
use wrapt_graph::{Graph, GraphError};

use sqlx::query_as;

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct PrefixRow {
    prefix: String,
    module: String,
    entity_type: String,
    autodetect: bool,
    children: Vec<String>,
}

async fn prefixes(g: &GraphDb) -> Vec<PrefixRow> {
    query_as("SELECT prefix, module, entity_type, autodetect, children FROM graph.prefix ORDER BY prefix")
        .fetch_all(g.test.admin())
        .await
        .unwrap()
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct KindRow {
    kind: String,
    label: String,
    inverse_label: String,
    symmetric: bool,
    owner_module: String,
    allowed_from: Option<Vec<String>>,
    allowed_to: Option<Vec<String>>,
}

async fn kinds(g: &GraphDb) -> Vec<KindRow> {
    query_as(
        "SELECT kind, label, inverse_label, \"symmetric\", owner_module, allowed_from, allowed_to \
         FROM graph.link_kind ORDER BY kind",
    )
    .fetch_all(g.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn sync_writes_prefix_and_link_kind_rows_matching_the_registry() {
    let g = graph_db().await;
    let p = prefixes(&g).await;
    assert_eq!(
        p,
        vec![
            PrefixRow {
                prefix: "GD".into(),
                module: "gadgets".into(),
                entity_type: "gadget".into(),
                autodetect: false,
                children: vec![]
            },
            PrefixRow {
                prefix: "WG".into(),
                module: "widgets".into(),
                entity_type: "widget".into(),
                autodetect: true,
                children: vec!["part".into()]
            },
        ]
    );
    let k = kinds(&g).await;
    let names: Vec<_> = k.iter().map(|r| r.kind.as_str()).collect();
    assert_eq!(
        names,
        [
            "about",
            "attached",
            "created_from",
            "discussed_in",
            "fx_blocks",
            "mentions",
            "relates_to",
            "works_on"
        ]
    );
    let blocks = k.iter().find(|r| r.kind == "fx_blocks").unwrap();
    assert_eq!(blocks.owner_module, "widgets");
    assert_eq!(blocks.label, "blocks");
    assert_eq!(blocks.inverse_label, "blocked by");
    assert!(!blocks.symmetric);
    assert_eq!(blocks.allowed_from, Some(vec!["WG".to_owned()]));
    assert_eq!(
        blocks.allowed_to,
        Some(vec!["WG".to_owned(), "GD".to_owned()])
    );
    let rel = k.iter().find(|r| r.kind == "relates_to").unwrap();
    assert!(rel.symmetric);
    assert_eq!(rel.owner_module, "graph");
    assert_eq!(
        (rel.allowed_from.as_ref(), rel.allowed_to.as_ref()),
        (None, None)
    );
}

#[tokio::test]
async fn sync_is_idempotent() {
    let g = graph_db().await;
    let (p, k) = (prefixes(&g).await, kinds(&g).await);
    g.graph
        .sync_registry(g.test.db(), &user_ctx("bob"))
        .await
        .unwrap();
    g.graph
        .sync_registry(g.test.db(), &user_ctx("bob"))
        .await
        .unwrap();
    assert_eq!((prefixes(&g).await, kinds(&g).await), (p, k));
}

#[tokio::test]
async fn sync_updates_autodetect_children_and_labels() {
    let g = graph_db().await;
    sqlx::raw_sql(
        "UPDATE graph.prefix SET autodetect = false, children = '{}' WHERE prefix = 'WG'; \
         UPDATE graph.link_kind SET label = 'old', inverse_label = 'old', allowed_to = null WHERE kind = 'fx_blocks'",
    )
    .execute(g.test.admin())
    .await
    .unwrap();
    g.graph
        .sync_registry(g.test.db(), &user_ctx("alice"))
        .await
        .unwrap();
    let wg = prefixes(&g)
        .await
        .into_iter()
        .find(|r| r.prefix == "WG")
        .unwrap();
    assert!(wg.autodetect);
    assert_eq!(wg.children, ["part"]);
    assert_eq!(wg.entity_type, "widget");
    let blocks = kinds(&g)
        .await
        .into_iter()
        .find(|r| r.kind == "fx_blocks")
        .unwrap();
    assert_eq!(blocks.label, "blocks");
    assert_eq!(blocks.inverse_label, "blocked by");
    assert_eq!(
        blocks.allowed_to,
        Some(vec!["WG".to_owned(), "GD".to_owned()])
    );
}

#[tokio::test]
async fn sync_fails_when_a_prefix_belongs_to_another_module() {
    let g = graph_db().await;
    sqlx::raw_sql("UPDATE graph.prefix SET module = 'elsewhere' WHERE prefix = 'WG'")
        .execute(g.test.admin())
        .await
        .unwrap();
    let e = g
        .graph
        .sync_registry(g.test.db(), &user_ctx("alice"))
        .await
        .unwrap_err();
    let GraphError::Registry(msg) = &e else {
        panic!("{e:?}")
    };
    assert!(
        msg.contains("WG") && msg.contains("elsewhere") && msg.contains("widgets"),
        "{msg}"
    );
    // nothing was changed by the failed run
    let wg = prefixes(&g)
        .await
        .into_iter()
        .find(|r| r.prefix == "WG")
        .unwrap();
    assert_eq!(wg.module, "elsewhere");
}

#[tokio::test]
async fn sync_fails_when_a_prefix_changes_its_entity_type() {
    let g = graph_db().await;
    sqlx::raw_sql("UPDATE graph.prefix SET entity_type = 'old' WHERE prefix = 'WG'")
        .execute(g.test.admin())
        .await
        .unwrap();
    let e = g
        .graph
        .sync_registry(g.test.db(), &user_ctx("alice"))
        .await
        .unwrap_err();
    let GraphError::Registry(msg) = &e else {
        panic!("{e:?}")
    };
    assert!(
        msg.contains("WG") && msg.contains("old") && msg.contains("widget"),
        "{msg}"
    );
    // nothing was changed by the failed run
    let wg = prefixes(&g)
        .await
        .into_iter()
        .find(|r| r.prefix == "WG")
        .unwrap();
    assert_eq!(wg.entity_type, "old");
}

#[tokio::test]
async fn sync_fails_when_a_link_kind_belongs_to_another_module() {
    let g = graph_db().await;
    sqlx::raw_sql("UPDATE graph.link_kind SET owner_module = 'elsewhere' WHERE kind = 'fx_blocks'")
        .execute(g.test.admin())
        .await
        .unwrap();
    let e = g
        .graph
        .sync_registry(g.test.db(), &user_ctx("alice"))
        .await
        .unwrap_err();
    let GraphError::Registry(msg) = &e else {
        panic!("{e:?}")
    };
    assert!(
        msg.contains("fx_blocks") && msg.contains("elsewhere"),
        "{msg}"
    );
}

#[tokio::test]
async fn sync_fails_when_a_first_time_prefix_already_has_aliases() {
    // `GD` has aliases before it is first registered: use a fresh database without a sync.
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    support::create_fixture_sequences(&test).await;
    sqlx::raw_sql(
        "INSERT INTO graph.prefix VALUES ('WG', 'widgets', 'widget', true, '{part}'); \
         INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
         VALUES ('00000000-0000-7000-8000-000000000001', 'WG', 1, 'widgets', 'widget', 'x', 'org'); \
         INSERT INTO graph.alias (alias, entity_id, reason) \
         VALUES ('GD-1', '00000000-0000-7000-8000-000000000001', 'imported')",
    )
    .execute(test.admin())
    .await
    .unwrap();
    let graph = Graph::new(fixture_registry());
    let e = graph
        .sync_registry(test.db(), &user_ctx("alice"))
        .await
        .unwrap_err();
    let GraphError::Registry(msg) = &e else {
        panic!("{e:?}")
    };
    assert!(msg.contains("GD") && msg.contains("alias"), "{msg}");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM graph.prefix WHERE prefix = 'GD'")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn sync_keeps_rows_that_are_no_longer_in_code() {
    let g = graph_db().await;
    sqlx::raw_sql(
        "INSERT INTO graph.prefix VALUES ('OLD', 'retired', 'thing', false, '{}'); \
         INSERT INTO graph.link_kind (kind, label, inverse_label, \"symmetric\", owner_module) \
         VALUES ('old_kind', 'a', 'b', false, 'retired')",
    )
    .execute(g.test.admin())
    .await
    .unwrap();
    g.graph
        .sync_registry(g.test.db(), &user_ctx("alice"))
        .await
        .unwrap();
    assert!(prefixes(&g).await.iter().any(|r| r.prefix == "OLD"));
    assert!(kinds(&g).await.iter().any(|r| r.kind == "old_kind"));
}
