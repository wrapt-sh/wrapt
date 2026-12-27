//! `sql::linked_to` and its query plan (plan T15). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use sqlx::{Postgres, QueryBuilder, query, query_scalar};
use support::write::widget;
use support::{GraphDb, graph_db, user_id, widgets_tx};
use uuid::Uuid;
use wrapt_graph::sql;
use wrapt_graph::{Access, GraphError, LinkDirection, LinkSource, NewLink};

/// A widget in the registry and in the module's own table, with the same id.
async fn module_widget(g: &GraphDb, title: &str) -> Uuid {
    let (id, _) = widget(g, title).await;
    query("INSERT INTO fx_widgets.widget (id, title) VALUES ($1, $2)")
        .bind(id)
        .bind(title)
        .execute(g.test.admin())
        .await
        .unwrap();
    id
}

async fn link(g: &GraphDb, from: Uuid, to: Uuid, kind: &str) {
    let mut tx = widgets_tx(g, "alice").await;
    g.graph
        .link(
            &mut tx,
            Access::System,
            NewLink {
                from,
                to,
                kind: kind.into(),
                source: LinkSource::User,
                anchor: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn linked_widgets(
    g: &GraphDb,
    kind: &str,
    target: Uuid,
    direction: LinkDirection,
) -> BTreeSet<Uuid> {
    let mut qb = QueryBuilder::<Postgres>::new("SELECT w.id FROM fx_widgets.widget w WHERE ");
    sql::linked_to(&mut qb, g.graph.registry(), "w.id", kind, target, direction).unwrap();
    let mut tx = widgets_tx(g, "alice").await;
    let ids: Vec<Uuid> = qb.build_query_scalar().fetch_all(&mut *tx).await.unwrap();
    tx.rollback().await.unwrap();
    ids.into_iter().collect()
}

#[tokio::test]
async fn the_fragment_filters_by_kind_target_and_direction() {
    let g = graph_db().await;
    let target = module_widget(&g, "Target").await;
    let blocker = module_widget(&g, "Blocker").await;
    let blocked = module_widget(&g, "Blocked").await;
    let related = module_widget(&g, "Related").await;
    let unrelated = module_widget(&g, "Unrelated").await;
    link(&g, blocker, target, "fx_blocks").await;
    link(&g, target, blocked, "fx_blocks").await;
    link(&g, related.max(target), related.min(target), "relates_to").await;
    link(&g, unrelated, blocked, "fx_blocks").await;

    let set = |ids: &[Uuid]| ids.iter().copied().collect::<BTreeSet<_>>();
    // Out: the row links to the target
    assert_eq!(
        linked_widgets(&g, "fx_blocks", target, LinkDirection::Out).await,
        set(&[blocker])
    );
    // In: the target links to the row
    assert_eq!(
        linked_widgets(&g, "fx_blocks", target, LinkDirection::In).await,
        set(&[blocked])
    );
    assert_eq!(
        linked_widgets(&g, "fx_blocks", target, LinkDirection::Both).await,
        set(&[blocker, blocked])
    );
    // a symmetric kind matches either way, whatever the direction
    for direction in [LinkDirection::Out, LinkDirection::In, LinkDirection::Both] {
        assert_eq!(
            linked_widgets(&g, "relates_to", target, direction).await,
            set(&[related]),
            "{direction:?}"
        );
    }
    // another target, another kind
    assert_eq!(
        linked_widgets(&g, "fx_blocks", blocked, LinkDirection::Out).await,
        set(&[target, unrelated])
    );
    assert!(
        linked_widgets(&g, "about", target, LinkDirection::Both)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn an_outer_alias_named_l_is_not_shadowed_by_the_probe() {
    let g = graph_db().await;
    let target = module_widget(&g, "Target").await;
    let blocker = module_widget(&g, "Blocker").await;
    link(&g, blocker, target, "fx_blocks").await;
    let mut qb = QueryBuilder::<Postgres>::new("SELECT l.id FROM fx_widgets.widget l WHERE ");
    sql::linked_to(
        &mut qb,
        g.graph.registry(),
        "l.id",
        "fx_blocks",
        target,
        LinkDirection::Out,
    )
    .unwrap();
    let mut tx = widgets_tx(&g, "alice").await;
    let ids: Vec<Uuid> = qb.build_query_scalar().fetch_all(&mut *tx).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(ids, vec![blocker]);
}

#[tokio::test]
async fn bad_input_is_rejected_and_values_are_bound() {
    let g = graph_db().await;
    let registry = g.graph.registry();
    let target = Uuid::from_u128(0xfeed);
    let mut qb = QueryBuilder::<Postgres>::new("select 1 from t where ");
    let err = sql::linked_to(
        &mut qb,
        registry,
        "w.id; drop table x",
        "fx_blocks",
        target,
        LinkDirection::Out,
    )
    .unwrap_err();
    assert!(matches!(err, GraphError::Invalid(_)));
    let err = sql::linked_to(
        &mut qb,
        registry,
        "w.id",
        "nope",
        target,
        LinkDirection::Out,
    )
    .unwrap_err();
    assert!(matches!(err, GraphError::Invalid(_)));

    let mut qb = QueryBuilder::<Postgres>::new("select 1 from t where ");
    sql::linked_to(
        &mut qb,
        registry,
        "t.id",
        "fx_blocks",
        target,
        LinkDirection::Out,
    )
    .unwrap();
    let text = qb.sql().as_str().to_owned();
    assert!(text.contains("$1") && text.contains("$2"), "{text}");
    assert!(
        !text.contains(&target.to_string()) && !text.contains("fx_blocks"),
        "{text}"
    );
}

/// The plan of the fragment-filtered query, as the widgets role runs it.
async fn plan(g: &GraphDb, target: Uuid, direction: LinkDirection) -> serde_json::Value {
    let mut qb = QueryBuilder::<Postgres>::new(
        "EXPLAIN (FORMAT JSON) SELECT w.id FROM fx_widgets.widget w WHERE ",
    );
    sql::linked_to(
        &mut qb,
        g.graph.registry(),
        "w.id",
        "fx_blocks",
        target,
        direction,
    )
    .unwrap();
    let mut tx = widgets_tx(g, "alice").await;
    let plan: serde_json::Value = qb.build_query_scalar().fetch_one(&mut *tx).await.unwrap();
    tx.rollback().await.unwrap();
    plan
}

/// Every `(Node Type, Relation Name)` below `node`.
fn scans(node: &serde_json::Value, out: &mut Vec<(String, Option<String>)>) {
    if let Some(t) = node.get("Node Type").and_then(|v| v.as_str()) {
        let rel = node
            .get("Relation Name")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        out.push((t.to_owned(), rel));
    }
    if let Some(children) = node.get("Plans").and_then(|v| v.as_array()) {
        for c in children {
            scans(c, out);
        }
    }
}

// The plans are printed for the changelog (`cargo nextest run --no-capture`).
#[allow(clippy::print_stdout)]
#[tokio::test]
async fn the_probe_is_an_index_only_scan_on_the_link_table() {
    let g = graph_db().await;
    let admin = g.test.admin();
    query(
        "INSERT INTO fx_widgets.widget (id, title) \
         SELECT md5('w' || g)::uuid, 'Widget ' || g FROM generate_series(1, 2000) g",
    )
    .execute(admin)
    .await
    .unwrap();
    query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
         SELECT md5('w' || g)::uuid, 'WG', 5000 + g, 'widgets', 'widget', 'Widget ' || g, 'org' \
         FROM generate_series(1, 2000) g",
    )
    .execute(admin)
    .await
    .unwrap();
    // five outgoing links per widget; `to` differs from `from` and is unique per `(g, k)`
    query(
        "INSERT INTO graph.link (id, from_id, to_id, kind, source, created_by, created_via) \
         SELECT md5('l' || g || '-' || k)::uuid, md5('w' || g)::uuid, \
                md5('w' || (((g + k * 37) % 2000) + 1))::uuid, 'fx_blocks', 'user', $1, '{}' \
         FROM generate_series(1, 2000) g, generate_series(1, 5) k",
    )
    .bind(user_id("alice").as_uuid())
    .execute(admin)
    .await
    .unwrap();
    let links: i64 = query_scalar("SELECT count(*) FROM graph.link")
        .fetch_one(admin)
        .await
        .unwrap();
    assert_eq!(links, 10_000);
    // VACUUM sets a page all-visible only once the hint bits of its tuples are set, and with
    // `synchronous_commit = off` (the local test server) that waits for the WAL writer. Flushing
    // the WAL first makes the visibility map deterministic; on a default server it is a no-op.
    query("SELECT pg_logical_emit_message(false, 'linked_to_test', 'flush', true)")
        .execute(admin)
        .await
        .unwrap();
    // VACUUM cannot mark a page all-visible while the database's xmin horizon is held back by a
    // neighbouring test process; the horizon advances as those finish, so vacuum again a bounded
    // number of times. The `Index Only Scan` assertions below stay the real check.
    let (mut pages, mut all_visible) = (0, 0);
    for attempt in 0..20 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        query("VACUUM ANALYZE graph.link")
            .execute(admin)
            .await
            .unwrap();
        (pages, all_visible) = sqlx::query_as::<_, (i32, i32)>(
            "SELECT relpages, relallvisible FROM pg_class WHERE oid = 'graph.link'::regclass",
        )
        .fetch_one(admin)
        .await
        .unwrap();
        if pages > 0 && all_visible == pages {
            break;
        }
    }
    assert!(
        pages > 0 && all_visible == pages,
        "graph.link: {all_visible} of {pages} pages all-visible after 20 vacuums"
    );

    let target: Uuid = query_scalar("SELECT md5('w' || 77)::uuid")
        .fetch_one(admin)
        .await
        .unwrap();
    for direction in [LinkDirection::Out, LinkDirection::In] {
        let plan = plan(&g, target, direction).await;
        println!("plan {direction:?}: {plan:#}");
        let mut nodes = Vec::new();
        scans(&plan[0]["Plan"], &mut nodes);
        let link_nodes: Vec<_> = nodes
            .iter()
            .filter(|(_, rel)| rel.as_deref() == Some("link"))
            .collect();
        assert!(
            !link_nodes.is_empty(),
            "{direction:?}: no graph.link access in {nodes:?}"
        );
        for (node_type, _) in &link_nodes {
            assert_ne!(node_type, "Seq Scan", "{direction:?}: {nodes:?}");
            assert_eq!(node_type, "Index Only Scan", "{direction:?}: {nodes:?}");
        }
    }
}

/// The fragment as it was before PF1: one `exists` probe per direction joined with `or`.
fn old_fragment(
    qb: &mut QueryBuilder<Postgres>,
    row_id: &str,
    kind: &str,
    target: Uuid,
    arms: &[(&str, &str)],
) {
    qb.push("(");
    for (i, (row_side, target_side)) in arms.iter().enumerate() {
        if i > 0 {
            qb.push(" or ");
        }
        qb.push(format!(
            "exists (select 1 from graph.link p where p.{row_side} = {row_id} and p.{target_side} = "
        ));
        qb.push_bind(target);
        qb.push(" and p.kind = ");
        qb.push_bind(kind.to_owned());
        qb.push(")");
    }
    qb.push(")");
}

#[tokio::test]
async fn the_in_subquery_returns_what_the_old_exists_fragment_returned() {
    let g = graph_db().await;
    let target = module_widget(&g, "Target").await;
    let a = module_widget(&g, "A").await;
    let b = module_widget(&g, "B").await;
    let c = module_widget(&g, "C").await;
    let d = module_widget(&g, "D").await;
    link(&g, a, target, "fx_blocks").await;
    link(&g, target, b, "fx_blocks").await;
    link(&g, c, b, "fx_blocks").await;
    link(&g, d.max(target), d.min(target), "relates_to").await;

    let old_set = |kind: &'static str, arms: &'static [(&'static str, &'static str)]| {
        let g = &g;
        async move {
            let mut qb =
                QueryBuilder::<Postgres>::new("SELECT w.id FROM fx_widgets.widget w WHERE ");
            old_fragment(&mut qb, "w.id", kind, target, arms);
            let mut tx = widgets_tx(g, "alice").await;
            let ids: Vec<Uuid> = qb.build_query_scalar().fetch_all(&mut *tx).await.unwrap();
            tx.rollback().await.unwrap();
            ids.into_iter().collect::<BTreeSet<_>>()
        }
    };
    let out: &[(&str, &str)] = &[("from_id", "to_id")];
    let inn: &[(&str, &str)] = &[("to_id", "from_id")];
    let both: &[(&str, &str)] = &[("from_id", "to_id"), ("to_id", "from_id")];
    for (kind, direction, arms) in [
        ("fx_blocks", LinkDirection::Out, out),
        ("fx_blocks", LinkDirection::In, inn),
        ("fx_blocks", LinkDirection::Both, both),
        ("relates_to", LinkDirection::Out, both),
        ("relates_to", LinkDirection::In, both),
    ] {
        let new = linked_widgets(&g, kind, target, direction).await;
        assert!(!new.is_empty(), "{kind} {direction:?}");
        assert_eq!(new, old_set(kind, arms).await, "{kind} {direction:?}");
    }
}

#[tokio::test]
async fn the_plan_starts_from_the_link_indexes_not_the_sort_index() {
    use wrapt_testkit::explain::{assert_plan_lacks, assert_plan_uses_index, explain_with};
    let g = graph_db().await;
    let admin = g.test.admin();
    let target = module_widget(&g, "Target").await;
    let a = module_widget(&g, "A").await;
    let b = module_widget(&g, "B").await;
    link(&g, a, target, "fx_blocks").await;
    link(&g, target, b, "fx_blocks").await;
    // a tasks-like table: 20k rows read through a sort index
    sqlx::raw_sql(
        "CREATE TABLE fx_widgets.sorted (id uuid PRIMARY KEY, prio int NOT NULL, \
         deleted_at timestamptz); \
         CREATE INDEX sorted_order ON fx_widgets.sorted (prio DESC, id) WHERE deleted_at IS NULL; \
         INSERT INTO fx_widgets.sorted SELECT md5('s' || g)::uuid, g % 5 FROM generate_series(1, 20000) g",
    )
    .execute(admin)
    .await
    .unwrap();
    for id in [a, b] {
        query("INSERT INTO fx_widgets.sorted (id, prio) VALUES ($1, 0)")
            .bind(id)
            .execute(admin)
            .await
            .unwrap();
    }
    // filler links, so the link table is large enough for the planner to prefer its indexes
    query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
         SELECT md5('f' || g)::uuid, 'WG', 5000 + g, 'widgets', 'widget', 'Filler ' || g, 'org' \
         FROM generate_series(1, 3000) g",
    )
    .execute(admin)
    .await
    .unwrap();
    query(
        "INSERT INTO graph.link (id, from_id, to_id, kind, source, created_by, created_via) \
         SELECT md5('fl' || g || '-' || k)::uuid, md5('f' || g)::uuid, \
                md5('f' || (((g + k * 37) % 3000) + 1))::uuid, 'fx_blocks', 'user', $1, '{}' \
         FROM generate_series(1, 3000) g, generate_series(1, 4) k",
    )
    .bind(user_id("alice").as_uuid())
    .execute(admin)
    .await
    .unwrap();
    query("ANALYZE fx_widgets.sorted")
        .execute(admin)
        .await
        .unwrap();
    query("ANALYZE graph.link").execute(admin).await.unwrap();

    for direction in [LinkDirection::Out, LinkDirection::In, LinkDirection::Both] {
        let mut qb = QueryBuilder::<Postgres>::new(
            "SELECT w.id FROM fx_widgets.sorted w WHERE w.deleted_at IS NULL AND ",
        );
        sql::linked_to(
            &mut qb,
            g.graph.registry(),
            "w.id",
            "fx_blocks",
            target,
            direction,
        )
        .unwrap();
        qb.push(" ORDER BY w.prio DESC, w.id LIMIT 51");
        let text = qb.sql().as_str().to_owned();
        let mut conn = g.test.connect_admin().await.unwrap();
        let arms = if direction == LinkDirection::Both {
            2
        } else {
            1
        };
        let plan = explain_with(&mut conn, &text, |mut q| {
            for _ in 0..arms {
                q = q.bind(target).bind("fx_blocks");
            }
            q
        })
        .await;
        let link_driven = plan.contains("link_to_idx") || plan.contains("link_from_idx");
        assert!(link_driven, "{direction:?}: {plan}");
        assert_plan_lacks(&plan, "SubPlan");
        assert_plan_lacks(&plan, "sorted_order");
        let _ = assert_plan_uses_index;
    }
}
