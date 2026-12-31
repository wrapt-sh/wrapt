//! Resolve (plan T13). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::write::{
    external, gadget, gadget_with, new_gadget, new_widget, raw_alias, restricted, widget,
    widget_with,
};
use support::{GraphDb, gadgets_tx, graph_db, graph_tx, principal, widgets_tx};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Principal, Role};
use wrapt_core::refs::Ref;
use wrapt_graph::{AliasReason, Resolution, ResolveState};
use wrapt_testkit::statements;

fn r(s: &str) -> Ref {
    s.parse().unwrap()
}

fn viewer(role: Role, principals: &[Uuid], classes: &[DataClass]) -> Principal {
    principal(role, principals, classes)
}

fn member() -> Principal {
    viewer(Role::Member, &[Uuid::from_u128(1)], &[])
}

async fn resolve_all(g: &GraphDb, v: &Principal, refs: &[&str]) -> Vec<Resolution> {
    let refs: Vec<Ref> = refs.iter().map(|s| r(s)).collect();
    let mut tx = widgets_tx(g, "alice").await;
    let out = g.graph.resolve(&mut tx, v, &refs).await.unwrap();
    tx.rollback().await.unwrap();
    out
}

async fn one(g: &GraphDb, v: &Principal, reference: &str) -> Resolution {
    resolve_all(g, v, &[reference]).await.pop().unwrap()
}

fn acl_org(class: Option<DataClass>) -> wrapt_graph::Acl {
    wrapt_graph::Acl {
        visibility: wrapt_graph::Visibility::Org,
        principals: vec![],
        data_class: class,
    }
}

async fn widget_acl(g: &GraphDb, title: &str, acl: wrapt_graph::Acl) -> Uuid {
    widget_with(
        g,
        wrapt_graph::NewEntity {
            acl,
            ..new_widget(title)
        },
    )
    .await
    .0
}

fn assert_unavailable(res: &Resolution, input: &str) {
    assert_eq!(
        res,
        &Resolution {
            reference: r(input),
            canonical_ref: None,
            id: None,
            module: None,
            entity_type: None,
            title: None,
            chip_state: None,
            state: ResolveState::Unavailable,
            url: None,
            redirected_from: None,
            project_id: None,
            shared_project_ids: Vec::new(),
        },
        "{input}"
    );
}

#[test]
fn states_serialise_in_snake_case() {
    for (s, text) in [
        (ResolveState::Active, "active"),
        (ResolveState::Archived, "archived"),
        (ResolveState::Merged, "merged"),
        (ResolveState::Deleted, "deleted"),
        (ResolveState::Restricted, "restricted"),
        (ResolveState::Unavailable, "unavailable"),
    ] {
        assert_eq!(serde_json::to_value(s).unwrap(), serde_json::json!(text));
    }
}

#[tokio::test]
async fn live_entities_give_full_chips_with_routes() {
    let g = graph_db().await;
    let a = widget_acl(&g, "Sprocket", acl_org(None)).await;
    let (b, _) = widget(&g, "Gear").await;
    let (_, _) = gadget(&g, "Lever").await;
    {
        let mut tx = widgets_tx(&g, "alice").await;
        g.graph
            .update_entity(
                &mut tx,
                a,
                wrapt_graph::EntityMetaPatch {
                    chip_state: Some(Some("open".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        g.graph.archive(&mut tx, b).await.unwrap();
        g.graph
            .register_child(
                &mut tx,
                wrapt_graph::NewChild {
                    id: Uuid::now_v7(),
                    parent: a,
                    kind: "part".into(),
                    title: "Bolt".into(),
                    chip_state: None,
                    acl: wrapt_graph::Acl::org(),
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let acct = external(&g, "cus_123:eu").await;

    let v = member();
    let out = resolve_all(
        &g,
        &v,
        &["WG-1", "WG-2", "WG-1/part-1", "GD-1", "gx:cus_123:eu"],
    )
    .await;

    let w1 = &out[0];
    assert_eq!(w1.state, ResolveState::Active);
    assert_eq!(w1.id, Some(a));
    assert_eq!(w1.canonical_ref, Some(r("WG-1")));
    assert_eq!(w1.module.as_deref(), Some("widgets"));
    assert_eq!(w1.entity_type.as_deref(), Some("widget"));
    assert_eq!(w1.title.as_deref(), Some("Sprocket"));
    assert_eq!(w1.chip_state.as_deref(), Some("open"));
    assert_eq!(w1.url.as_deref(), Some("/widgets/WG-1"));
    assert_eq!(w1.redirected_from, None);

    assert_eq!(out[1].state, ResolveState::Archived);
    assert_eq!(out[1].id, Some(b));
    assert_eq!(out[1].title.as_deref(), Some("Gear"));

    let child = &out[2];
    assert_eq!(child.state, ResolveState::Active);
    assert_eq!(child.canonical_ref, Some(r("WG-1/part-1")));
    assert_eq!(child.entity_type.as_deref(), Some("widget_part"));
    assert_eq!(child.url.as_deref(), Some("/widgets/WG-1/parts/1"));
    assert_eq!(child.title.as_deref(), Some("Bolt"));

    assert_eq!(out[3].url.as_deref(), Some("/gadgets/GD-1"));
    assert_eq!(out[3].module.as_deref(), Some("gadgets"));

    let ext = &out[4];
    assert_eq!(ext.state, ResolveState::Active);
    assert_eq!(ext.id, Some(acct));
    assert_eq!(ext.canonical_ref, Some(r("gx:cus_123:eu")));
    assert_eq!(ext.url.as_deref(), Some("/gadgets/accounts/cus_123%3Aeu"));
}

#[tokio::test]
async fn a_data_class_the_viewer_lacks_gives_restricted() {
    let g = graph_db().await;
    let me = Uuid::from_u128(1);
    widget_acl(&g, "Payroll run", acl_org(Some(DataClass::CrmPii))).await;
    widget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: restricted(&[me], Some(DataClass::CrmPii)),
            ..new_widget("Board notes")
        },
    )
    .await;

    for (reference, v) in [
        ("WG-1", viewer(Role::Member, &[me], &[])),
        ("WG-1", viewer(Role::Admin, &[me], &[DataClass::Revenue])),
        ("WG-2", viewer(Role::Member, &[me], &[])),
    ] {
        let res = one(&g, &v, reference).await;
        assert_eq!(res.state, ResolveState::Restricted, "{reference}");
        assert_eq!(res.module.as_deref(), Some("widgets"));
        assert_eq!(res.entity_type.as_deref(), Some("widget"));
        assert_eq!(res.canonical_ref, Some(r(reference)));
        assert!(res.title.is_none() && res.chip_state.is_none() && res.url.is_none());
        assert!(res.id.is_none());
    }

    let with_class = viewer(Role::Member, &[me], &[DataClass::CrmPii]);
    for reference in ["WG-1", "WG-2"] {
        assert_eq!(
            one(&g, &with_class, reference).await.state,
            ResolveState::Active
        );
    }
}

#[tokio::test]
async fn unavailable_is_identical_in_every_case() {
    let g = graph_db().await;
    let owner = Uuid::from_u128(7);
    widget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: restricted(&[owner], None),
            ..new_widget("Secret")
        },
    )
    .await;
    let v = member();
    let inputs = [
        "WG-1",
        "WG-404",
        "ZZ-1",
        "gx:nope",
        "WG-1/part-9",
        "QQ-3@01:40",
    ];
    let out = resolve_all(&g, &v, &inputs).await;
    for (res, input) in out.iter().zip(inputs) {
        assert_unavailable(res, input);
    }
}

#[tokio::test]
async fn guests_see_only_what_names_them() {
    let g = graph_db().await;
    let guest_id = Uuid::from_u128(9);
    widget(&g, "Org wide").await;
    widget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: restricted(&[guest_id], None),
            ..new_widget("Shared with guest")
        },
    )
    .await;
    let guest = viewer(Role::Guest, &[guest_id], &[]);
    assert_unavailable(&one(&g, &guest, "WG-1").await, "WG-1");
    let full = one(&g, &guest, "WG-2").await;
    assert_eq!(full.state, ResolveState::Active);
    assert_eq!(full.title.as_deref(), Some("Shared with guest"));
}

#[tokio::test]
async fn deleted_purged_and_erased_are_tombstones_for_content_readers_only() {
    let g = graph_db().await;
    let me = Uuid::from_u128(1);
    let (deleted, _) = widget(&g, "Trash").await;
    let (purged, _) = widget(&g, "Gone").await;
    let (erased, _) = widget(&g, "Private").await;
    let gated = widget_acl(&g, "Gated trash", acl_org(Some(DataClass::CrmPii))).await;
    let hidden = widget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_widget("Hidden trash")
        },
    )
    .await
    .0;
    {
        let mut tx = widgets_tx(&g, "alice").await;
        for id in [deleted, purged, gated, hidden] {
            g.graph.delete(&mut tx, id).await.unwrap();
        }
        g.graph.purge(&mut tx, purged).await.unwrap();
        g.graph.erase(&mut tx, erased).await.unwrap();
        tx.commit().await.unwrap();
    }
    let v = viewer(Role::Member, &[me], &[]);
    let out = resolve_all(&g, &v, &["WG-1", "WG-2", "WG-3", "WG-4", "WG-5"]).await;
    for (res, key) in out.iter().take(3).zip(["WG-1", "WG-2", "WG-3"]) {
        assert_eq!(res.state, ResolveState::Deleted, "{key}");
        assert_eq!(res.canonical_ref, Some(r(key)));
        assert!(res.title.is_none() && res.chip_state.is_none() && res.url.is_none());
        assert_eq!(res.module.as_deref(), Some("widgets"));
        assert!(res.id.is_some());
    }
    assert_eq!(out[3].state, ResolveState::Restricted);
    assert_unavailable(&out[4], "WG-5");
}

async fn merge(g: &GraphDb, loser: Uuid, winner: Uuid) {
    let mut tx = gadgets_tx(g, "alice").await;
    g.graph.merge(&mut tx, loser, winner).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_merged_loser_resolves_to_the_survivor() {
    let g = graph_db().await;
    let me = Uuid::from_u128(1);
    let (loser, _) = gadget(&g, "Duplicate").await; // GD-1
    let (winner, _) = gadget(&g, "Survivor").await; // GD-2
    let (gated_loser, _) = gadget(&g, "Duplicate two").await; // GD-3
    let gated_winner = gadget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: acl_org(Some(DataClass::CrmPii)),
            ..new_gadget("Gated survivor")
        },
    )
    .await
    .0; // GD-4
    let (hidden_loser, _) = gadget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_gadget("Hidden duplicate")
        },
    )
    .await; // GD-5
    let (open_winner, _) = gadget(&g, "Open survivor").await; // GD-6
    merge(&g, loser, winner).await;
    merge(&g, gated_loser, gated_winner).await;
    merge(&g, hidden_loser, open_winner).await;

    let v = viewer(Role::Member, &[me], &[]);
    let out = resolve_all(&g, &v, &["GD-1", "GD-3@01:00", "GD-5"]).await;

    let m = &out[0];
    assert_eq!(m.state, ResolveState::Merged);
    assert_eq!(m.id, Some(winner));
    assert_eq!(m.canonical_ref, Some(r("GD-2")));
    assert_eq!(m.title.as_deref(), Some("Survivor"));
    assert_eq!(m.url.as_deref(), Some("/gadgets/GD-2"));
    assert_eq!(m.redirected_from, Some(r("GD-1")));

    let gated = &out[1];
    assert_eq!(gated.state, ResolveState::Restricted);
    assert_eq!(gated.canonical_ref, Some(r("GD-4")));
    assert_eq!(gated.redirected_from, Some(r("GD-3@01:00")));
    assert!(gated.title.is_none() && gated.id.is_none());

    assert_unavailable(&out[2], "GD-5");
}

#[tokio::test]
async fn an_alias_resolves_to_its_target() {
    let g = graph_db().await;
    let (id, _) = widget(&g, "Imported").await;
    raw_alias(&g, "ENG-123", id, "imported").await;
    let res = one(&g, &member(), "ENG-123").await;
    assert_eq!(res.state, ResolveState::Active);
    assert_eq!(res.id, Some(id));
    assert_eq!(res.canonical_ref, Some(r("WG-1")));
    assert_eq!(res.redirected_from, Some(r("ENG-123")));
    assert_eq!(res.url.as_deref(), Some("/widgets/WG-1"));

    // a target the viewer cannot see exist is unavailable through the alias too
    let hidden = viewer(Role::Guest, &[Uuid::from_u128(1)], &[]);
    assert_unavailable(&one(&g, &hidden, "ENG-123").await, "ENG-123");
}

#[tokio::test]
async fn anchors_stay_in_the_reference_only() {
    let g = graph_db().await;
    widget(&g, "Recording").await;
    let res = one(&g, &member(), "WG-1@01:40").await;
    assert_eq!(res.reference, r("WG-1@01:40"));
    assert_eq!(res.canonical_ref, Some(r("WG-1")));
    assert_eq!(res.redirected_from, None);
    let frag = one(&g, &member(), "WG-1#b7f3").await;
    assert_eq!(frag.reference, r("WG-1#b7f3"));
    assert_eq!(frag.canonical_ref, Some(r("WG-1")));
}

async fn mixed_fixture(g: &GraphDb) -> Vec<&'static str> {
    let (a, _) = widget(g, "A").await; // WG-1
    let (b, _) = widget(g, "B").await; // WG-2
    widget_acl(g, "Gated", acl_org(Some(DataClass::CrmPii))).await; // WG-3
    let (loser, _) = gadget(g, "Loser").await; // GD-1
    let (winner, _) = gadget(g, "Winner").await; // GD-2
    external(g, "acct_1").await;
    raw_alias(g, "ENG-9", a, "imported").await;
    {
        let mut tx = widgets_tx(g, "alice").await;
        g.graph.archive(&mut tx, b).await.unwrap();
        g.graph
            .register_child(
                &mut tx,
                wrapt_graph::NewChild {
                    id: Uuid::now_v7(),
                    parent: a,
                    kind: "part".into(),
                    title: "Bolt".into(),
                    chip_state: None,
                    acl: wrapt_graph::Acl::org(),
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    merge(g, loser, winner).await;
    vec![
        "WG-1",
        "WG-2",
        "WG-3",
        "WG-1/part-1",
        "WG-1/part-7",
        "GD-1",
        "GD-2@00:10",
        "gx:acct_1",
        "gx:missing",
        "ENG-9",
        "ENG-10",
        "WG-99",
        "ZZ-1",
    ]
}

#[tokio::test]
async fn a_batch_equals_resolving_each_alone_in_input_order() {
    let g = graph_db().await;
    let base = mixed_fixture(&g).await;
    let batch: Vec<&str> = (0..100).map(|i| base[(i * 7) % base.len()]).collect();
    let v = member();
    let all = resolve_all(&g, &v, &batch).await;
    assert_eq!(all.len(), 100);
    for (res, input) in all.iter().zip(&batch) {
        assert_eq!(&res.reference, &r(input));
        assert_eq!(res, &one(&g, &v, input).await, "{input}");
    }
    let states: std::collections::HashSet<_> = all.iter().map(|x| x.state).collect();
    for s in [
        ResolveState::Active,
        ResolveState::Archived,
        ResolveState::Merged,
        ResolveState::Restricted,
        ResolveState::Unavailable,
    ] {
        assert!(states.contains(&s), "{s:?} missing from the batch");
    }
}

async fn statements_of(g: &GraphDb, refs: &[&str]) -> Vec<String> {
    let refs: Vec<Ref> = refs.iter().map(|s| r(s)).collect();
    let mut tx = widgets_tx(g, "alice").await;
    let capture = statements::capture();
    g.graph.resolve(&mut tx, &member(), &refs).await.unwrap();
    let out = capture.finish();
    tx.rollback().await.unwrap();
    out
}

#[tokio::test]
async fn a_batch_issues_two_statements_whatever_its_size() {
    let g = graph_db().await;
    let base = mixed_fixture(&g).await;
    let small = statements_of(&g, &base).await;
    // one finds the entities, one reads what the viewer may see of them
    assert_eq!(small.len(), 2, "unexpected statements: {small:#?}");
    let big: Vec<&str> = (0..300).map(|i| base[i % base.len()]).collect();
    let large = statements_of(&g, &big).await;
    assert_eq!(
        small, large,
        "the statement count must not grow with the batch"
    );
    let one_ref = statements_of(&g, &["WG-1"]).await;
    assert!(one_ref.len() <= small.len());
}

#[tokio::test]
async fn resolve_works_in_module_and_graph_transactions() {
    let g = graph_db().await;
    widget(&g, "Shared").await;
    let refs = [r("WG-1")];
    let v = member();
    let mut tx = gadgets_tx(&g, "alice").await;
    let a = g.graph.resolve(&mut tx, &v, &refs).await.unwrap();
    tx.rollback().await.unwrap();
    let mut tx = graph_tx(&g, "alice").await;
    let b = g.graph.resolve_one(&mut tx, &v, &refs[0]).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(a[0].state, ResolveState::Active);
    assert_eq!(a[0], b);
    let _ = AliasReason::Imported;
}
