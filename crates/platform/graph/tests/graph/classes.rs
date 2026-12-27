//! Multi-class entities (ADR-0009 "As built (multi-class-entities)", ADR-0008): the class set of
//! `graph.entity.data_classes`, `register_entity_with_classes`, `set_acl`, the union reads and the
//! class sets on graph's own events. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::Value;
use sqlx::{Row, query, query_as};
use support::write::{gadget, new_gadget, new_widget, widget, widget_with};
use support::{GraphDb, gadgets_tx, graph_db, outbox_db, principal, user_id, widgets_tx};
use uuid::Uuid;
use wrapt_core::principal::{
    DataClass, DataClassSet, Principal, PrincipalKind, Role, Scope, ScopeSet,
};
use wrapt_core::refs::{HumanKey, Ref};
use wrapt_graph::{
    Access, Acl, EntityMetaPatch, GraphError, LinkDirection, LinkKey, LinkSource, LinksQuery,
    NewEntity, NewLink, ResolveState, Visibility,
};

const ME: Uuid = Uuid::from_u128(1);

fn set(classes: &[DataClass]) -> DataClassSet {
    classes.iter().copied().collect()
}

fn two() -> DataClassSet {
    set(&[DataClass::Revenue, DataClass::CrmPii])
}

fn acl_for(classes: DataClassSet) -> Acl {
    Acl {
        visibility: Visibility::Org,
        principals: Vec::new(),
        data_class: classes.iter().next(),
    }
}

fn holding(classes: &[DataClass]) -> Principal {
    principal(Role::Member, &[ME], classes)
}

fn revenue_only() -> Principal {
    holding(&[DataClass::Revenue])
}

fn both() -> Principal {
    holding(&[DataClass::Revenue, DataClass::CrmPii])
}

/// A personal access token of someone who holds both classes but is scoped to some `dc:` terms.
fn pat(scopes: &[&str]) -> Principal {
    Principal::new(
        wrapt_core::id::UserId::from_uuid(ME),
        Role::Member,
        PrincipalKind::Pat,
    )
    .with_data_classes(two())
    .with_scopes(
        scopes
            .iter()
            .map(|s| s.parse::<Scope>().unwrap())
            .collect::<ScopeSet>(),
    )
}

async fn register_widget(g: &GraphDb, title: &str, classes: DataClassSet) -> (Uuid, HumanKey) {
    let e = NewEntity {
        acl: acl_for(classes),
        ..new_widget(title)
    };
    let id = e.id;
    let mut tx = widgets_tx(g, "alice").await;
    let key = g
        .graph
        .register_entity_with_classes(&mut tx, e, classes)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (id, key)
}

async fn register_gadget(g: &GraphDb, title: &str, classes: DataClassSet) -> (Uuid, HumanKey) {
    let e = NewEntity {
        acl: acl_for(classes),
        ..new_gadget(title)
    };
    let id = e.id;
    let mut tx = gadgets_tx(g, "alice").await;
    let key = g
        .graph
        .register_entity_with_classes(&mut tx, e, classes)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (id, key)
}

async fn set_acl_widget(
    g: &GraphDb,
    id: Uuid,
    acl: &Acl,
    classes: DataClassSet,
) -> Result<bool, GraphError> {
    let mut tx = widgets_tx(g, "alice").await;
    let r = g.graph.set_acl(&mut tx, id, acl, classes).await;
    if r.is_ok() {
        tx.commit().await.unwrap();
    }
    r
}

/// `(data_class, data_classes)` of the stored row.
async fn columns(g: &GraphDb, id: Uuid) -> (Option<String>, Vec<String>) {
    let r = query("SELECT data_class, data_classes FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(g.test.admin())
        .await
        .unwrap();
    (r.get("data_class"), r.get("data_classes"))
}

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

async fn visible(g: &GraphDb, who: &Principal, id: Uuid) -> bool {
    let mut tx = widgets_tx(g, "alice").await;
    let out = g.graph.filter_visible(&mut tx, who, &[id]).await.unwrap();
    tx.rollback().await.unwrap();
    out.contains(&id)
}

async fn has_entity_acl(g: &GraphDb, who: &Principal, id: Uuid) -> bool {
    let mut tx = widgets_tx(g, "alice").await;
    let out = g.graph.entity_acl(&mut tx, who, &[id]).await.unwrap();
    tx.rollback().await.unwrap();
    out.contains_key(&id)
}

/// Every graph read of `reference`/`id` as `who`: true when all of them show the entity, false
/// when all hide its content; a mix fails the test.
async fn reads_show(g: &GraphDb, who: &Principal, id: Uuid, reference: &str) -> bool {
    let shown = visible(g, who, id).await;
    assert_eq!(has_entity_acl(g, who, id).await, shown, "entity_acl");
    let mut tx = widgets_tx(g, "alice").await;
    let r = g
        .graph
        .resolve_one(&mut tx, who, &reference.parse::<Ref>().unwrap())
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    if shown {
        assert_eq!(r.state, ResolveState::Active, "resolve");
        assert_eq!(r.id, Some(id));
        assert!(r.title.is_some() && r.url.is_some());
    } else {
        assert_eq!(r.state, ResolveState::Restricted, "resolve");
        assert!(r.id.is_none() && r.title.is_none() && r.chip_state.is_none() && r.url.is_none());
        assert!(r.module.is_some() && r.entity_type.is_some());
    }
    shown
}

// ---------------------------------------------------------------- writes

#[tokio::test]
async fn register_with_classes_writes_the_primary_and_the_whole_set() {
    let g = graph_db().await;
    let (id, _) = register_widget(&g, "Both", two()).await;
    assert_eq!(
        columns(&g, id).await,
        (Some("revenue".into()), names(&["revenue", "crm.pii"]))
    );
    let (one, _) = register_widget(&g, "One", set(&[DataClass::CrmPii])).await;
    assert_eq!(
        columns(&g, one).await,
        (Some("crm.pii".into()), names(&["crm.pii"]))
    );
    let (none, _) = register_widget(&g, "None", DataClassSet::empty()).await;
    assert_eq!(columns(&g, none).await, (None, vec![]));
}

#[tokio::test]
async fn register_with_classes_needs_the_primary_to_be_the_first_class() {
    let g = graph_db().await;
    for acl in [
        Acl {
            data_class: Some(DataClass::CrmPii),
            ..Acl::org()
        },
        Acl::org(),
    ] {
        let mut tx = widgets_tx(&g, "alice").await;
        let err = g
            .graph
            .register_entity_with_classes(
                &mut tx,
                NewEntity {
                    acl,
                    ..new_widget("Mismatch")
                },
                two(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, GraphError::Invalid(_)), "{err:?}");
    }
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .register_entity_with_classes(
            &mut tx,
            NewEntity {
                acl: Acl {
                    data_class: Some(DataClass::Revenue),
                    ..Acl::org()
                },
                ..new_widget("Mismatch")
            },
            DataClassSet::empty(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::Invalid(_)), "{err:?}");
}

#[tokio::test]
async fn single_class_registration_stores_the_set_of_its_class() {
    let g = graph_db().await;
    let (a, _) = widget_with(
        &g,
        NewEntity {
            acl: Acl {
                data_class: Some(DataClass::Revenue),
                ..Acl::org()
            },
            ..new_widget("A")
        },
    )
    .await;
    assert_eq!(
        columns(&g, a).await,
        (Some("revenue".into()), names(&["revenue"]))
    );
    let (b, _) = widget(&g, "B").await;
    assert_eq!(columns(&g, b).await, (None, vec![]));
    let (c, _) = gadget(&g, "C").await;
    assert_eq!(columns(&g, c).await, (None, vec![]));
}

// ---------------------------------------------------------------- reads

/// The entity holds `{revenue, crm.pii}`, created either way; every read requires both classes.
#[tokio::test]
async fn every_read_requires_every_class_of_a_registered_or_raised_entity() {
    let g = graph_db().await;
    let (registered, k1) = register_widget(&g, "Registered", two()).await;
    let (raised, k2) = widget_with(
        &g,
        NewEntity {
            acl: Acl {
                data_class: Some(DataClass::Revenue),
                ..Acl::org()
            },
            ..new_widget("Raised")
        },
    )
    .await;
    assert!(
        set_acl_widget(&g, raised, &acl_for(two()), two())
            .await
            .unwrap()
    );
    for (id, key) in [(registered, k1), (raised, k2)] {
        let key = key.to_string();
        assert!(!reads_show(&g, &revenue_only(), id, &key).await);
        assert!(!reads_show(&g, &holding(&[DataClass::CrmPii]), id, &key).await);
        assert!(!reads_show(&g, &holding(&[]), id, &key).await);
        assert!(reads_show(&g, &both(), id, &key).await);
        assert!(reads_show(&g, &Principal::system(), id, &key).await);
    }
}

#[tokio::test]
async fn links_and_mentions_hide_a_multi_class_endpoint_from_a_reader_of_one_class() {
    let g = graph_db().await;
    let (src, _) = widget(&g, "Source").await;
    let (target, key) = register_gadget(&g, "Two classes", two()).await;
    {
        let mut tx = widgets_tx(&g, "alice").await;
        assert!(
            g.graph
                .link(
                    &mut tx,
                    Access::System,
                    NewLink {
                        from: src,
                        to: target,
                        kind: "fx_blocks".into(),
                        source: LinkSource::User,
                        anchor: None,
                    },
                )
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
    }
    let others = |who: Principal| {
        let g = &g;
        async move {
            let mut tx = widgets_tx(g, "alice").await;
            let page = g
                .graph
                .links(
                    &mut tx,
                    &who,
                    src,
                    &LinksQuery {
                        direction: LinkDirection::Out,
                        ..LinksQuery::default()
                    },
                )
                .await
                .unwrap();
            tx.rollback().await.unwrap();
            page.items.iter().map(|i| i.other.id).collect::<Vec<_>>()
        }
    };
    assert!(others(revenue_only()).await.is_empty());
    assert_eq!(others(both()).await, vec![target]);

    // a mention is created only by a viewer who can read the target
    let (from, _) = widget(&g, "Writer").await;
    let text = format!("see [[{key}]]");
    let mention = |who: Principal| {
        let (g, text) = (&g, text.clone());
        async move {
            let mut tx = widgets_tx(g, "alice").await;
            let diff = g
                .graph
                .sync_mentions_in_markdown(&mut tx, Access::Viewer(&who), from, "body", &text)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            diff.added
        }
    };
    assert_eq!(mention(revenue_only()).await, 0);
    assert_eq!(mention(both()).await, 1);
}

async fn insert_row(
    g: &GraphDb,
    key: &str,
    data_class: Option<&str>,
    data_classes: &[&str],
) -> Uuid {
    let id = Uuid::now_v7();
    query(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility, \
         acl_principals, data_class, data_classes) \
         VALUES ($1, $2, 'tasks', 'thing', 'Row', 'org', '{}', $3, $4)",
    )
    .bind(id)
    .bind(format!("gx:{key}"))
    .bind(data_class)
    .bind(names(data_classes))
    .execute(g.test.admin())
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn a_token_narrowed_by_dc_scopes_does_not_read_a_multi_class_entity() {
    let g = graph_db().await;
    let id = insert_row(&g, "two", Some("revenue"), &["revenue", "crm.pii"]).await;
    let narrowed = pat(&["tasks:read", "dc:revenue"]);
    let wide = pat(&["tasks:read", "dc:revenue", "dc:crm.pii"]);
    assert!(!visible(&g, &narrowed, id).await);
    assert!(!has_entity_acl(&g, &narrowed, id).await);
    assert!(visible(&g, &wide, id).await);
    assert!(has_entity_acl(&g, &wide, id).await);
}

#[tokio::test]
async fn a_row_of_the_previous_binary_is_judged_by_its_primary_class_and_a_stale_set_only_restricts()
 {
    let g = graph_db().await;
    // N-1: the primary class set, the set column left empty
    let n1 = insert_row(&g, "n1", Some("revenue"), &[]).await;
    // N-1 changed the primary class and left the old set behind
    let stale = insert_row(&g, "stale", Some("revenue"), &["crm.pii"]).await;
    // a set without a primary
    let set_only = insert_row(&g, "setonly", None, &["revenue"]).await;
    let plain = insert_row(&g, "plain", None, &[]).await;

    assert!(visible(&g, &revenue_only(), n1).await);
    assert!(!visible(&g, &holding(&[]), n1).await);
    // the union is {revenue, crm.pii}: a holder of one class is over-restricted, never under
    assert!(!visible(&g, &revenue_only(), stale).await);
    assert!(visible(&g, &both(), stale).await);
    assert!(visible(&g, &revenue_only(), set_only).await);
    assert!(!visible(&g, &holding(&[]), set_only).await);
    assert!(visible(&g, &holding(&[]), plain).await);

    let mut tx = widgets_tx(&g, "alice").await;
    let acls = g
        .graph
        .entity_acl_any(&mut tx, &[n1, stale, set_only, plain])
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(acls[&n1].classes, set(&[DataClass::Revenue]));
    assert_eq!(acls[&stale].classes, two());
    assert_eq!(acls[&set_only].classes, set(&[DataClass::Revenue]));
    assert_eq!(acls[&plain].classes, DataClassSet::empty());
}

#[tokio::test]
async fn entity_acl_classes_is_the_union_and_snapshot_carries_it() {
    let g = graph_db().await;
    let (id, _) = register_widget(&g, "Both", two()).await;
    let (single, _) = register_widget(&g, "Single", set(&[DataClass::Revenue])).await;
    let (open, _) = widget(&g, "Open").await;
    let mut tx = widgets_tx(&g, "alice").await;
    let acls = g
        .graph
        .entity_acl(&mut tx, &Principal::system(), &[id, single, open])
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(acls[&id].classes, two());
    assert_eq!(acls[&id].acl.data_class, Some(DataClass::Revenue));
    let snap = acls[&id].snapshot();
    assert_eq!(snap.visibility, wrapt_events::Visibility::Org);
    assert_eq!(snap.data_class.as_deref(), Some("revenue"));
    assert_eq!(snap.data_classes, names(&["revenue", "crm.pii"]));
    assert_eq!(snap.required_classes().unwrap(), two());
    // a single class is an ordinary single-class snapshot
    let s = acls[&single].snapshot();
    assert_eq!(s.data_class.as_deref(), Some("revenue"));
    assert!(s.data_classes.is_empty());
    let o = acls[&open].snapshot();
    assert!(o.data_class.is_none() && o.data_classes.is_empty());
}

// ---------------------------------------------------------------- update_entity

#[tokio::test]
async fn update_entity_keeps_the_set_for_the_primary_replaces_it_for_another_class_and_clears_it() {
    let g = graph_db().await;
    let (id, _) = register_widget(&g, "Both", two()).await;
    let update = |acl: Acl| {
        let g = &g;
        async move {
            let mut tx = widgets_tx(g, "alice").await;
            g.graph
                .update_entity(
                    &mut tx,
                    id,
                    EntityMetaPatch {
                        acl: Some(acl),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
    };
    // a title-only patch leaves both columns alone
    {
        let mut tx = widgets_tx(&g, "alice").await;
        g.graph
            .update_entity(
                &mut tx,
                id,
                EntityMetaPatch {
                    title: Some("Renamed".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(
        columns(&g, id).await,
        (Some("revenue".into()), names(&["revenue", "crm.pii"]))
    );
    // the primary class: the set stays
    update(Acl {
        data_class: Some(DataClass::Revenue),
        ..Acl::org()
    })
    .await;
    assert_eq!(
        columns(&g, id).await,
        (Some("revenue".into()), names(&["revenue", "crm.pii"]))
    );
    // a class already in the set but not the primary: the set stays (never lowered)
    update(Acl {
        data_class: Some(DataClass::CrmPii),
        ..Acl::org()
    })
    .await;
    assert_eq!(
        columns(&g, id).await,
        (Some("crm.pii".into()), names(&["revenue", "crm.pii"]))
    );
    // another class replaces the set
    update(Acl {
        data_class: Some(DataClass::Secrets),
        ..Acl::org()
    })
    .await;
    assert_eq!(
        columns(&g, id).await,
        (Some("secrets".into()), names(&["secrets"]))
    );
    // none clears it
    update(Acl::org()).await;
    assert_eq!(columns(&g, id).await, (None, vec![]));
}

// ---------------------------------------------------------------- set_acl

#[tokio::test]
async fn set_acl_is_owner_checked_and_needs_the_primary_to_be_the_first_class() {
    let g = graph_db().await;
    let (id, _) = register_widget(&g, "Both", two()).await;
    // the gadgets module does not own a widget
    let mut tx = gadgets_tx(&g, "alice").await;
    let err = g
        .graph
        .set_acl(&mut tx, id, &acl_for(two()), two())
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err:?}");
    tx.rollback().await.unwrap();

    let err = set_acl_widget(
        &g,
        id,
        &Acl {
            data_class: Some(DataClass::CrmPii),
            ..Acl::org()
        },
        two(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, GraphError::Invalid(_)), "{err:?}");
    let err = set_acl_widget(&g, Uuid::now_v7(), &acl_for(two()), two())
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotFound), "{err:?}");
    // nothing changed
    assert_eq!(
        columns(&g, id).await,
        (Some("revenue".into()), names(&["revenue", "crm.pii"]))
    );
}

#[tokio::test]
async fn set_acl_refuses_merged_and_purged_rows_like_update_entity() {
    let g = graph_db().await;
    let (id, _) = register_widget(&g, "Both", two()).await;
    support::write::set_state(&g, id, "purged", None).await;
    let err = set_acl_widget(&g, id, &acl_for(two()), two())
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::InvalidState(_)), "{err:?}");
}

#[tokio::test]
async fn set_acl_writes_visibility_principals_and_the_set_in_one_update() {
    let g = graph_db().await;
    let (id, _) = widget(&g, "Plain").await;
    let (a, b) = (Uuid::from_u128(30), Uuid::from_u128(20));
    let acl = Acl {
        visibility: Visibility::Restricted,
        principals: vec![a, b, a],
        data_class: Some(DataClass::Revenue),
    };
    assert!(set_acl_widget(&g, id, &acl, two()).await.unwrap());
    let r = query("SELECT visibility, acl_principals FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(g.test.admin())
        .await
        .unwrap();
    assert_eq!(r.get::<String, _>("visibility"), "restricted");
    assert_eq!(r.get::<Vec<Uuid>, _>("acl_principals"), vec![b, a]);
    assert_eq!(
        columns(&g, id).await,
        (Some("revenue".into()), names(&["revenue", "crm.pii"]))
    );
    // an empty set clears both columns
    assert!(
        set_acl_widget(
            &g,
            id,
            &Acl {
                data_class: None,
                ..acl.clone()
            },
            DataClassSet::empty()
        )
        .await
        .unwrap()
    );
    assert_eq!(columns(&g, id).await, (None, vec![]));
}

async fn acl_events(g: &GraphDb) -> Vec<Value> {
    query("SELECT acl FROM events.outbox WHERE type = 'graph.entity.acl_changed' ORDER BY id")
        .fetch_all(g.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get("acl"))
        .collect()
}

#[tokio::test]
async fn raising_the_set_emits_exactly_one_complete_acl_changed() {
    // keeping the primary: {revenue} -> {revenue, crm.pii}; changing it: {crm.pii} -> {revenue, crm.pii}
    for from in [DataClass::Revenue, DataClass::CrmPii] {
        let (g, _events) = outbox_db().await;
        let (id, _) = register_widget(&g, "Thread", set(&[from])).await;
        assert!(
            acl_events(&g).await.is_empty(),
            "registration emits nothing"
        );

        assert!(
            set_acl_widget(&g, id, &acl_for(two()), two())
                .await
                .unwrap()
        );
        let events = acl_events(&g).await;
        assert_eq!(events.len(), 1, "from {from}: {events:?}");
        assert_eq!(events[0]["data_class"], "revenue");
        assert_eq!(
            events[0]["data_classes"],
            serde_json::json!(["revenue", "crm.pii"])
        );

        // the same call again is a no-op: no write, no event
        assert!(
            !set_acl_widget(&g, id, &acl_for(two()), two())
                .await
                .unwrap()
        );
        assert_eq!(acl_events(&g).await.len(), 1);
    }
}

#[tokio::test]
async fn changing_only_the_principals_or_dropping_to_one_class_emits_one_event_each() {
    let (g, _events) = outbox_db().await;
    let (id, _) = register_widget(&g, "Thread", two()).await;
    let narrowed = Acl {
        visibility: Visibility::Restricted,
        principals: vec![Uuid::from_u128(5)],
        data_class: Some(DataClass::Revenue),
    };
    assert!(set_acl_widget(&g, id, &narrowed, two()).await.unwrap());
    assert!(
        set_acl_widget(&g, id, &narrowed, set(&[DataClass::Revenue]))
            .await
            .unwrap()
    );
    let events = acl_events(&g).await;
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["data_class"], "revenue");
    assert!(events[1].get("data_classes").is_none());
}

// ---------------------------------------------------------------- link and merge events

#[tokio::test]
async fn link_and_merge_events_carry_the_class_set() {
    let (g, _events) = outbox_db().await;
    let (src, _) = widget(&g, "Source").await;
    let (target, _) = register_gadget(&g, "Two", two()).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .link(
            &mut tx,
            Access::System,
            NewLink {
                from: src,
                to: target,
                kind: "fx_blocks".into(),
                source: LinkSource::User,
                anchor: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .unlink(
            &mut tx,
            Access::System,
            LinkKey {
                from: src,
                to: target,
                kind: "fx_blocks".into(),
                source: LinkSource::User,
                anchor: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let rows: Vec<(String, Value)> =
        query_as("SELECT type, acl FROM events.outbox WHERE type LIKE 'graph.link.%' ORDER BY id")
            .fetch_all(g.test.admin())
            .await
            .unwrap();
    assert_eq!(rows.len(), 2);
    for (t, acl) in &rows {
        assert_eq!(acl["data_class"], "revenue", "{t}");
        assert_eq!(
            acl["data_classes"],
            serde_json::json!(["revenue", "crm.pii"]),
            "{t}"
        );
    }

    // a merge: the conjunction of a single-class loser and a two-class winner is the union
    let (loser, _) = register_widget(&g, "Loser", set(&[DataClass::Revenue])).await;
    let (winner, _) = register_widget(&g, "Winner", set(&[DataClass::CrmPii])).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph.merge(&mut tx, loser, winner).await.unwrap();
    tx.commit().await.unwrap();
    let merged: Value =
        sqlx::query_scalar("SELECT acl FROM events.outbox WHERE type = 'graph.entity.merged'")
            .fetch_one(g.test.admin())
            .await
            .unwrap();
    assert_eq!(merged["data_class"], "revenue");
    assert_eq!(
        merged["data_classes"],
        serde_json::json!(["revenue", "crm.pii"])
    );
}

#[tokio::test]
async fn a_user_mention_event_carries_the_class_set() {
    let (g, _events) = outbox_db().await;
    let (id, _) = register_widget(&g, "Two", two()).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .sync_user_mentions(&mut tx, id, "body", &[user_id("bob")])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let acl: Value =
        sqlx::query_scalar("SELECT acl FROM events.outbox WHERE type = 'graph.user.mentioned'")
            .fetch_one(g.test.admin())
            .await
            .unwrap();
    assert_eq!(
        acl["data_classes"],
        serde_json::json!(["revenue", "crm.pii"])
    );
}
