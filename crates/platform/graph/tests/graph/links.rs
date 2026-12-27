//! Links (plan T9). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use rstest::rstest;
use sqlx::{FromRow, query, query_as};
use support::write::{
    clone_graph, external, gadget, gadget_with, link_count, new_gadget, new_widget, restricted,
    set_state, wait_for_lock_waiter, widget, widget_with,
};
use support::{GraphDb, gadgets_tx, graph_db, principal, user_id, widgets_tx};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Principal, Role};
use wrapt_core::refs::{Anchor, Fragment};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_graph::{Access, GraphError, GraphEvent, LinkKey, LinkSource, NewLink};

#[derive(Debug, FromRow)]
struct LinkRow {
    id: Uuid,
    from_id: Uuid,
    to_id: Uuid,
    kind: String,
    source: String,
    anchor: Option<serde_json::Value>,
    anchor_key: String,
    created_by: Uuid,
    created_via: serde_json::Value,
}

async fn links(g: &GraphDb) -> Vec<LinkRow> {
    query_as(
        "SELECT id, from_id, to_id, kind, source, anchor, anchor_key, created_by, created_via \
         FROM graph.link ORDER BY created_at, id",
    )
    .fetch_all(g.test.admin())
    .await
    .unwrap()
}

fn new_link(from: Uuid, to: Uuid, kind: &str) -> NewLink {
    NewLink {
        from,
        to,
        kind: kind.into(),
        source: LinkSource::User,
        anchor: None,
    }
}

fn key_of(l: &NewLink) -> LinkKey {
    LinkKey {
        from: l.from,
        to: l.to,
        kind: l.kind.clone(),
        source: l.source,
        anchor: l.anchor.clone(),
    }
}

fn member(id: Uuid, classes: &[DataClass]) -> Principal {
    principal(Role::Member, &[id], classes)
}

async fn link_as_system(g: &GraphDb, l: NewLink) -> Result<bool, GraphError> {
    let mut tx = widgets_tx(g, "alice").await;
    let r = g.graph.link(&mut tx, Access::System, l).await;
    if r.is_ok() {
        tx.commit().await.unwrap();
    }
    r
}

#[tokio::test]
async fn link_creates_once_and_emits_once() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    g.sink.take();
    let mut tx = widgets_tx(&g, "alice").await;
    assert!(
        g.graph
            .link(&mut tx, Access::System, new_link(a, b, "about"))
            .await
            .unwrap()
    );
    assert!(
        !g.graph
            .link(&mut tx, Access::System, new_link(a, b, "about"))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    let rows = links(&g).await;
    assert_eq!(rows.len(), 1);
    let l = &rows[0];
    assert_eq!(
        (l.from_id, l.to_id, l.kind.as_str(), l.source.as_str()),
        (a, b, "about", "user")
    );
    assert_eq!(l.anchor, None);
    assert_eq!(l.anchor_key, "");
    assert_eq!(l.created_by, user_id("alice").as_uuid());
    assert_eq!(l.created_via["type"], "user");
    assert_eq!(
        g.sink.take(),
        vec![GraphEvent::LinkCreated {
            link_id: l.id,
            from: a,
            to: b,
            kind: "about".into(),
            source: "user".into(),
        }]
    );
}

#[tokio::test]
async fn sources_and_anchors_are_stored() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    let t = |secs| Some(Anchor::Time(secs));
    let f = Some(Anchor::Fragment(Fragment::new("b7f3").unwrap()));
    let mut tx = widgets_tx(&g, "bob").await;
    for (source, anchor) in [
        (LinkSource::User, t(100)),
        (LinkSource::User, t(300)),
        (LinkSource::User, f),
        (LinkSource::Agent, None),
        (LinkSource::System, None),
    ] {
        let l = NewLink {
            source,
            anchor,
            ..new_link(a, b, "discussed_in")
        };
        assert!(g.graph.link(&mut tx, Access::System, l).await.unwrap());
    }
    tx.commit().await.unwrap();
    let mut got: Vec<_> = links(&g)
        .await
        .into_iter()
        .map(|l| (l.source, l.anchor_key, l.anchor))
        .collect();
    got.sort_by(|x, y| (&x.0, &x.1).cmp(&(&y.0, &y.1)));
    let json = |v: serde_json::Value| Some(v);
    assert_eq!(
        got,
        vec![
            ("agent".to_owned(), String::new(), None),
            ("system".to_owned(), String::new(), None),
            (
                "user".to_owned(),
                "f:b7f3".to_owned(),
                json(serde_json::json!({"fragment": "b7f3"}))
            ),
            (
                "user".to_owned(),
                "t:100".to_owned(),
                json(serde_json::json!({"t": 100}))
            ),
            (
                "user".to_owned(),
                "t:300".to_owned(),
                json(serde_json::json!({"t": 300}))
            ),
        ]
    );
}

#[tokio::test]
async fn symmetric_links_are_stored_smaller_id_first_and_found_from_both_sides() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    let (small, large) = (a.min(b), a.max(b));
    g.sink.take();
    // from the larger id
    assert!(
        link_as_system(&g, new_link(large, small, "relates_to"))
            .await
            .unwrap()
    );
    let rows = links(&g).await;
    assert_eq!((rows[0].from_id, rows[0].to_id), (small, large));
    // the other direction is the same link
    assert!(
        !link_as_system(&g, new_link(small, large, "relates_to"))
            .await
            .unwrap()
    );
    assert_eq!(link_count(&g).await, 1);
    assert_eq!(g.sink.take().len(), 1);
    // unlink from either side
    let mut tx = widgets_tx(&g, "alice").await;
    let key = key_of(&new_link(large, small, "relates_to"));
    assert!(g.graph.unlink(&mut tx, Access::System, key).await.unwrap());
    tx.commit().await.unwrap();
    assert_eq!(link_count(&g).await, 0);
}

#[tokio::test]
async fn the_reserved_kind_unknown_kinds_and_self_links_are_rejected() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    for (l, why) in [
        (new_link(a, b, "mentions"), "reserved kind"),
        (new_link(a, b, "no_such_kind"), "unknown kind"),
        (new_link(a, a, "about"), "self-link"),
    ] {
        let err = link_as_system(&g, l).await.unwrap_err();
        assert!(matches!(err, GraphError::Invalid(_)), "{why}: {err}");
        assert_eq!(err.error_code(), ErrorCode::ValidationFailed);
    }
    assert_eq!(link_count(&g).await, 0);
}

#[tokio::test]
async fn allowed_prefix_lists_are_enforced_and_external_endpoints_pass_only_null_lists() {
    let g = graph_db().await;
    let (w, _) = widget(&g, "W").await;
    let (w2, _) = widget(&g, "W2").await;
    let (d, _) = gadget(&g, "D").await;
    let ext = external(&g, "acct_1").await;
    // fx_blocks: from WG, to WG or GD
    assert!(
        link_as_system(&g, new_link(w, d, "fx_blocks"))
            .await
            .unwrap()
    );
    assert!(
        link_as_system(&g, new_link(w, w2, "fx_blocks"))
            .await
            .unwrap()
    );
    for (from, to, why) in [
        (d, w, "from GD is not allowed"),
        (w, ext, "an external target against a set list"),
        (ext, w, "an external source against a set list"),
    ] {
        let err = link_as_system(&g, new_link(from, to, "fx_blocks"))
            .await
            .unwrap_err();
        assert!(matches!(err, GraphError::Invalid(_)), "{why}: {err}");
    }
    // a kind with null lists accepts an external endpoint
    assert!(link_as_system(&g, new_link(w, ext, "about")).await.unwrap());
    // a child carries its parent's prefix: a part of WG-1 is a WG
    let mut tx = widgets_tx(&g, "alice").await;
    let child = wrapt_graph::NewChild {
        id: Uuid::now_v7(),
        parent: w,
        kind: "part".into(),
        title: "Part".into(),
        chip_state: None,
        acl: wrapt_graph::Acl::org(),
    };
    let child_id = child.id;
    g.graph.register_child(&mut tx, child).await.unwrap();
    assert!(
        g.graph
            .link(&mut tx, Access::System, new_link(child_id, d, "fx_blocks"))
            .await
            .unwrap()
    );
}

#[rstest]
#[case("deleted")]
#[case("merged")]
#[case("erased")]
#[case("purged")]
#[tokio::test]
async fn links_to_or_from_inactive_entities_fail(#[case] state: &str) {
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    let (c, _) = widget(&g, "C").await;
    set_state(&g, b, state, (state == "merged").then_some(c)).await;
    for (from, to) in [(a, b), (b, a)] {
        let err = link_as_system(&g, new_link(from, to, "about"))
            .await
            .unwrap_err();
        assert!(matches!(err, GraphError::InvalidState(_)), "{err}");
        assert_eq!(err.error_code(), ErrorCode::Conflict);
    }
    // archived is fine
    set_state(&g, b, "archived", None).await;
    assert!(link_as_system(&g, new_link(a, b, "about")).await.unwrap());
}

#[tokio::test]
async fn a_viewer_must_read_both_endpoints_and_never_learns_which_one_failed() {
    let g = graph_db().await;
    let me = Uuid::from_u128(100);
    let (open, _) = widget(&g, "Open").await;
    let (hidden, _) = widget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: restricted(&[Uuid::from_u128(200)], None),
            ..new_widget("Hidden")
        },
    )
    .await;
    let (mine, _) = widget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: restricted(&[me], None),
            ..new_widget("Mine")
        },
    )
    .await;
    let (gated, _) = gadget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: wrapt_graph::Acl {
                data_class: Some(DataClass::CrmPii),
                ..wrapt_graph::Acl::org()
            },
            ..new_gadget("Gated")
        },
    )
    .await;
    let nobody = Uuid::now_v7();

    let try_link = |viewer: Principal, from: Uuid, to: Uuid| {
        let g = &g;
        async move {
            let mut tx = widgets_tx(g, "alice").await;
            let r = g
                .graph
                .link(
                    &mut tx,
                    Access::Viewer(&viewer),
                    new_link(from, to, "about"),
                )
                .await;
            if r.is_ok() {
                tx.commit().await.unwrap();
            }
            r
        }
    };
    // unreadable `to`, unreadable `from`, unknown id, missing data class: all NotFound
    let errs = [
        try_link(member(me, &[]), open, hidden).await,
        try_link(member(me, &[]), hidden, open).await,
        try_link(member(me, &[]), open, nobody).await,
        try_link(member(me, &[]), nobody, open).await,
        try_link(member(me, &[]), open, gated).await,
    ];
    for r in errs {
        let err = r.unwrap_err();
        assert!(matches!(err, GraphError::NotFound), "{err}");
        assert_eq!(err.error_code(), ErrorCode::NotFound);
    }
    assert_eq!(link_count(&g).await, 0);
    // readable: own ACL entry, the data class, a restricted entity the viewer is in
    assert!(try_link(member(me, &[]), open, mine).await.unwrap());
    assert!(
        try_link(member(me, &[DataClass::CrmPii]), open, gated)
            .await
            .unwrap()
    );
    // a guest reads only what names them
    let guest = principal(Role::Guest, &[me], &[]);
    assert!(matches!(
        try_link(guest.clone(), open, mine).await.unwrap_err(),
        GraphError::NotFound
    ));
    assert!(try_link(guest, mine, mine).await.is_err());
}

#[tokio::test]
async fn unlink_removes_by_natural_key_and_emits_deleted() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    let l = NewLink {
        anchor: Some(Anchor::Time(100)),
        ..new_link(a, b, "discussed_in")
    };
    link_as_system(&g, l.clone()).await.unwrap();
    let id = links(&g).await[0].id;
    g.sink.take();

    let mut tx = widgets_tx(&g, "alice").await;
    // a different anchor or source is a different link
    let other_anchor = LinkKey {
        anchor: Some(Anchor::Time(101)),
        ..key_of(&l)
    };
    assert!(
        !g.graph
            .unlink(&mut tx, Access::System, other_anchor)
            .await
            .unwrap()
    );
    let other_source = LinkKey {
        source: LinkSource::Agent,
        ..key_of(&l)
    };
    assert!(
        !g.graph
            .unlink(&mut tx, Access::System, other_source)
            .await
            .unwrap()
    );
    assert!(
        g.graph
            .unlink(&mut tx, Access::System, key_of(&l))
            .await
            .unwrap()
    );
    assert!(
        !g.graph
            .unlink(&mut tx, Access::System, key_of(&l))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(link_count(&g).await, 0);
    assert_eq!(
        g.sink.take(),
        vec![GraphEvent::LinkDeleted {
            link_id: id,
            from: a,
            to: b,
            kind: "discussed_in".into(),
            source: "user".into(),
        }]
    );
}

#[tokio::test]
async fn unlink_for_a_viewer_needs_both_endpoints_readable() {
    let g = graph_db().await;
    let me = Uuid::from_u128(100);
    let (a, _) = widget(&g, "A").await;
    let (hidden, _) = widget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: restricted(&[Uuid::from_u128(200)], None),
            ..new_widget("Hidden")
        },
    )
    .await;
    let l = new_link(a, hidden, "about");
    link_as_system(&g, l.clone()).await.unwrap();
    let viewer = member(me, &[]);
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .unlink(&mut tx, Access::Viewer(&viewer), key_of(&l))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotFound), "{err}");
    drop(tx);
    assert_eq!(link_count(&g).await, 1);
}

async fn insert_derived(g: &GraphDb, from: Uuid, to: Uuid, kind: &str, source: &str) -> Uuid {
    let id = Uuid::now_v7();
    query(
        "INSERT INTO graph.link (id, from_id, to_id, kind, source, anchor_key, created_by, created_via) \
         VALUES ($1, $2, $3, $4, $5, '', $6, '{}')",
    )
    .bind(id)
    .bind(from)
    .bind(to)
    .bind(kind)
    .bind(source)
    .bind(user_id("alice").as_uuid())
    .execute(g.test.admin())
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn unlink_by_id_removes_stored_links_but_not_derived_ones() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    let fk = insert_derived(&g, a, b, "about", "fk:subject").await;
    let mention = insert_derived(&g, a, b, "mentions", "mention:body").await;
    link_as_system(&g, new_link(a, b, "attached"))
        .await
        .unwrap();
    let user_link = links(&g)
        .await
        .into_iter()
        .find(|l| l.source == "user")
        .unwrap()
        .id;
    g.sink.take();

    let mut tx = widgets_tx(&g, "alice").await;
    for id in [fk, mention] {
        let err = g
            .graph
            .unlink_by_id(&mut tx, Access::System, id)
            .await
            .unwrap_err();
        assert!(matches!(err, GraphError::ProtectedLink(_)), "{err}");
        assert_eq!(err.error_code(), ErrorCode::Conflict);
    }
    assert!(
        !g.graph
            .unlink_by_id(&mut tx, Access::System, Uuid::now_v7())
            .await
            .unwrap()
    );
    assert!(
        g.graph
            .unlink_by_id(&mut tx, Access::System, user_link)
            .await
            .unwrap()
    );
    assert!(
        !g.graph
            .unlink_by_id(&mut tx, Access::System, user_link)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(link_count(&g).await, 2);
    assert_eq!(
        g.sink.take(),
        vec![GraphEvent::LinkDeleted {
            link_id: user_link,
            from: a,
            to: b,
            kind: "attached".into(),
            source: "user".into(),
        }]
    );
}

#[tokio::test]
async fn unlink_by_id_for_a_viewer_hides_links_to_unreadable_entities() {
    let g = graph_db().await;
    let me = Uuid::from_u128(100);
    let (a, _) = widget(&g, "A").await;
    let (hidden, _) = widget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: restricted(&[Uuid::from_u128(200)], None),
            ..new_widget("Hidden")
        },
    )
    .await;
    link_as_system(&g, new_link(a, hidden, "about"))
        .await
        .unwrap();
    let id = links(&g).await[0].id;
    let protected = insert_derived(&g, a, hidden, "about", "fk:subject").await;
    let viewer = member(me, &[]);
    let mut tx = widgets_tx(&g, "alice").await;
    // an unreadable endpoint looks exactly like an unknown id, protected or not
    for id in [id, protected, Uuid::now_v7()] {
        assert!(
            !g.graph
                .unlink_by_id(&mut tx, Access::Viewer(&viewer), id)
                .await
                .unwrap()
        );
    }
    drop(tx);
    assert_eq!(link_count(&g).await, 2);

    // a protected link whose endpoints the viewer can read still says so
    let (b, _) = widget(&g, "B").await;
    let readable = insert_derived(&g, a, b, "about", "fk:subject").await;
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .unlink_by_id(&mut tx, Access::Viewer(&viewer), readable)
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::ProtectedLink(_)), "{err}");
}

async fn fk_targets(g: &GraphDb, from: Uuid) -> Vec<Uuid> {
    let mut rows: Vec<Uuid> = sqlx::query_scalar(
        "SELECT to_id FROM graph.link WHERE from_id = $1 AND kind = 'about' AND source = 'fk:subject'",
    )
    .bind(from)
    .fetch_all(g.test.admin())
    .await
    .unwrap();
    rows.sort();
    rows
}

async fn set_fk(g: &GraphDb, from: Uuid, to: Option<Uuid>) -> Result<(), GraphError> {
    let mut tx = widgets_tx(g, "alice").await;
    let r = g
        .graph
        .set_fk_link(&mut tx, from, to, "about", "subject")
        .await;
    if r.is_ok() {
        tx.commit().await.unwrap();
    }
    r
}

#[tokio::test]
async fn set_fk_link_keeps_zero_or_one_link() {
    let g = graph_db().await;
    let (w, _) = widget(&g, "Owner").await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = gadget(&g, "B").await;
    g.sink.take();

    set_fk(&g, w, Some(a)).await.unwrap();
    assert_eq!(fk_targets(&g, w).await, vec![a]);
    let l = &links(&g).await[0];
    assert_eq!(
        (l.source.as_str(), l.anchor_key.as_str()),
        ("fk:subject", "")
    );
    assert_eq!(l.created_by, user_id("alice").as_uuid());
    assert_eq!(g.sink.take().len(), 1);

    // repeating is a no-op, with no events
    set_fk(&g, w, Some(a)).await.unwrap();
    assert_eq!(fk_targets(&g, w).await, vec![a]);
    assert_eq!(g.sink.take(), vec![]);

    // changing the target replaces the link
    set_fk(&g, w, Some(b)).await.unwrap();
    assert_eq!(fk_targets(&g, w).await, vec![b]);
    let events = g.sink.take();
    assert!(
        matches!(events.as_slice(), [GraphEvent::LinkDeleted { to, .. }, GraphEvent::LinkCreated { to: new, .. }] if *to == a && *new == b),
        "{events:?}"
    );

    // None removes it, and repeating that is a no-op
    set_fk(&g, w, None).await.unwrap();
    assert_eq!(fk_targets(&g, w).await, Vec::<Uuid>::new());
    assert_eq!(g.sink.take().len(), 1);
    set_fk(&g, w, None).await.unwrap();
    assert_eq!(g.sink.take(), vec![]);
}

#[tokio::test]
async fn set_fk_link_accepts_the_fk_prefix_and_leaves_other_sources_alone() {
    let g = graph_db().await;
    let (w, _) = widget(&g, "Owner").await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    link_as_system(&g, new_link(w, a, "about")).await.unwrap(); // a user link of the same kind
    insert_derived(&g, w, a, "about", "fk:other").await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .set_fk_link(&mut tx, w, Some(b), "about", "fk:subject")
        .await
        .unwrap();
    g.graph
        .set_fk_link(&mut tx, w, None, "about", "subject")
        .await
        .unwrap();
    g.graph
        .set_fk_link(&mut tx, w, Some(b), "about", "subject")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(fk_targets(&g, w).await, vec![b]);
    assert_eq!(link_count(&g).await, 3);
}

#[tokio::test]
async fn set_fk_link_is_owner_checked_on_from_and_validates_the_target() {
    let g = graph_db().await;
    let (w, _) = widget(&g, "Owner").await;
    let (a, _) = widget(&g, "A").await;
    let mut tx = gadgets_tx(&g, "alice").await;
    let err = g
        .graph
        .set_fk_link(&mut tx, w, Some(a), "about", "subject")
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
    drop(tx);

    // the target may be deleted but not merged, erased or purged
    set_state(&g, a, "deleted", None).await;
    set_fk(&g, w, Some(a)).await.unwrap();
    for state in ["merged", "erased", "purged"] {
        let (t, _) = widget(&g, "T").await;
        let (m, _) = widget(&g, "M").await;
        set_state(&g, t, state, (state == "merged").then_some(m)).await;
        let err = set_fk(&g, w, Some(t)).await.unwrap_err();
        assert!(matches!(err, GraphError::InvalidState(_)), "{state}: {err}");
    }
    assert!(matches!(
        set_fk(&g, w, Some(w)).await.unwrap_err(),
        GraphError::Invalid(_)
    ));
    assert!(matches!(
        set_fk(&g, w, Some(Uuid::now_v7())).await.unwrap_err(),
        GraphError::NotFound
    ));
    assert!(matches!(
        set_fk(&g, Uuid::now_v7(), Some(a)).await.unwrap_err(),
        GraphError::NotFound
    ));

    // bad kind, reserved kind, symmetric kind, bad field, prefix not allowed by the kind
    let (d, _) = gadget(&g, "D").await;
    let mut tx = widgets_tx(&g, "alice").await;
    for (kind, field, to) in [
        ("no_such_kind", "subject", a),
        ("mentions", "subject", a),
        ("relates_to", "subject", a),
        ("about", "Bad Field", a),
        ("fx_blocks", "subject", d), // allowed: WG -> GD, so use ext below for the failing case
    ] {
        let r = g.graph.set_fk_link(&mut tx, w, Some(to), kind, field).await;
        if kind == "fx_blocks" {
            r.unwrap();
        } else {
            assert!(
                matches!(r.unwrap_err(), GraphError::Invalid(_)),
                "{kind} {field}"
            );
        }
    }
    let ext = external(&g, "acct_1").await;
    let err = g
        .graph
        .set_fk_link(&mut tx, w, Some(ext), "fx_blocks", "other")
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::Invalid(_)), "{err}");
}

#[tokio::test]
async fn a_widgets_transaction_links_across_modules_with_only_derived_grants() {
    let g = graph_db().await;
    let (w, _) = widget(&g, "W").await;
    let (d, _) = gadget(&g, "D").await;
    assert!(
        link_as_system(&g, new_link(w, d, "fx_blocks"))
            .await
            .unwrap()
    );
    assert!(
        link_as_system(&g, new_link(d, w, "relates_to"))
            .await
            .unwrap()
    );
    // the gadgets module can link too: links are not owner-checked
    let mut tx = gadgets_tx(&g, "bob").await;
    let l = new_link(w, d, "attached");
    assert!(g.graph.link(&mut tx, Access::System, l).await.unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_set_fk_link_calls_leave_exactly_one_link() {
    let g = graph_db().await;
    let (w, _) = widget(&g, "Owner").await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;

    let mut tx1 = widgets_tx(&g, "alice").await;
    g.graph
        .set_fk_link(&mut tx1, w, Some(a), "about", "subject")
        .await
        .unwrap();
    let mut tx2 = widgets_tx(&g, "bob").await;
    let graph = clone_graph(&g);
    let second = tokio::spawn(async move {
        graph
            .set_fk_link(&mut tx2, w, Some(b), "about", "subject")
            .await
            .unwrap();
        tx2.commit().await.unwrap();
    });
    wait_for_lock_waiter(g.test.admin()).await;
    assert!(
        !second.is_finished(),
        "the second writer must wait for the `from` row"
    );
    tx1.commit().await.unwrap();
    second.await.unwrap();
    // the later committer's desired set, never the union
    assert_eq!(fk_targets(&g, w).await, vec![b]);
}

/// Runs the real lifecycle function `op` on `b` in a widgets transaction that is left open, so
/// the test can decide when it commits.
async fn start_change(g: &GraphDb, op: &str, b: Uuid, survivor: Uuid) -> wrapt_db::Tx {
    let mut tx = widgets_tx(g, "bob").await;
    match op {
        "merged" => {
            g.graph.merge(&mut tx, b, survivor).await.unwrap();
        }
        "deleted" => g.graph.delete(&mut tx, b).await.unwrap(),
        "purged" => {
            g.graph.delete(&mut tx, b).await.unwrap();
            g.graph.purge(&mut tx, b).await.unwrap();
        }
        "erased" => g.graph.erase(&mut tx, b).await.unwrap(),
        other => panic!("unknown operation {other}"),
    }
    tx
}

#[rstest]
#[case("merged")]
#[case("purged")]
#[case("erased")]
#[case("deleted")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn link_waits_for_a_concurrent_lifecycle_change_of_the_target_and_then_fails(
    #[case] op: &str,
) {
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    let (survivor, _) = widget(&g, "Survivor").await;
    // the real lifecycle function holds the target row and has not committed
    let changer = start_change(&g, op, b, survivor).await;
    let mut tx = widgets_tx(&g, "alice").await;
    let graph = clone_graph(&g);
    let call = tokio::spawn(async move {
        let r = graph
            .link(&mut tx, Access::System, new_link(a, b, "about"))
            .await;
        (r, tx)
    });
    wait_for_lock_waiter(g.test.admin()).await;
    assert!(
        !call.is_finished(),
        "link must be blocked on the target row"
    );
    changer.commit().await.unwrap();
    let (result, tx) = call.await.unwrap();
    let err = result.unwrap_err();
    assert!(matches!(err, GraphError::InvalidState(_)), "{err}");
    drop(tx);
    assert_eq!(
        link_count(&g).await,
        0,
        "no link to a non-active row exists afterwards"
    );
}

#[rstest]
#[case("erased", 0)]
#[case("purged", 0)]
#[case("merged", 1)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn link_that_wins_the_race_is_removed_or_moved_by_the_later_lifecycle_change(
    #[case] op: &str,
    #[case] links_left: i64,
) {
    // the opposite order: the link is created first, the lifecycle change waits for it
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    let (survivor, _) = widget(&g, "Survivor").await;
    let mut tx = widgets_tx(&g, "alice").await;
    assert!(
        g.graph
            .link(&mut tx, Access::System, new_link(a, b, "about"))
            .await
            .unwrap()
    );
    let graph = clone_graph(&g);
    let db = g.test.db().clone();
    let op_owned = op.to_owned();
    let changer = tokio::spawn(async move {
        let mut c = wrapt_db::Tx::begin(&db, support::WIDGETS, &support::user_ctx("bob"))
            .await
            .unwrap();
        match op_owned.as_str() {
            "merged" => {
                graph.merge(&mut c, b, survivor).await.unwrap();
            }
            "purged" => {
                graph.delete(&mut c, b).await.unwrap();
                graph.purge(&mut c, b).await.unwrap();
            }
            _ => graph.erase(&mut c, b).await.unwrap(),
        }
        c.commit().await.unwrap();
    });
    wait_for_lock_waiter(g.test.admin()).await;
    assert!(!changer.is_finished(), "the change must wait for the link");
    tx.commit().await.unwrap();
    changer.await.unwrap();
    assert_eq!(link_count(&g).await, links_left);
    if links_left > 0 {
        let to: Uuid = sqlx::query_scalar("SELECT to_id FROM graph.link")
            .fetch_one(g.test.admin())
            .await
            .unwrap();
        assert_eq!(to, survivor, "the link was repointed to the survivor");
    }
}

#[rstest]
#[case::survivor_hidden(200, false, 1)]
#[case::survivor_readable(100, true, 0)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unlink_by_id_authorises_against_the_endpoints_after_a_concurrent_merge(
    #[case] survivor_principal: u128,
    #[case] deleted: bool,
    #[case] links_left: i64,
) {
    let g = graph_db().await;
    let me = Uuid::from_u128(100);
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    let (survivor, _) = widget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: restricted(&[Uuid::from_u128(survivor_principal)], None),
            ..new_widget("Survivor")
        },
    )
    .await;
    link_as_system(&g, new_link(a, b, "attached"))
        .await
        .unwrap();
    let link_id = links(&g).await[0].id;
    // the merge repoints the link to the survivor and has not committed
    let changer = start_change(&g, "merged", b, survivor).await;
    let mut tx = widgets_tx(&g, "alice").await;
    let graph = clone_graph(&g);
    let call = tokio::spawn(async move {
        let viewer = member(me, &[]);
        let r = graph
            .unlink_by_id(&mut tx, Access::Viewer(&viewer), link_id)
            .await;
        if r.is_ok() {
            tx.commit().await.unwrap();
        }
        r
    });
    wait_for_lock_waiter(g.test.admin()).await;
    assert!(!call.is_finished(), "unlink_by_id must wait for the merge");
    changer.commit().await.unwrap();
    assert_eq!(call.await.unwrap().unwrap(), deleted);
    assert_eq!(link_count(&g).await, links_left);
}

/// An admin transaction holding `FOR UPDATE` on `id`, as a concurrent writer would.
async fn hold_for_update(g: &GraphDb, id: Uuid) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut holder = g.test.admin().begin().await.unwrap();
    query("SELECT 1 FROM graph.entity WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *holder)
        .await
        .unwrap();
    holder
}

async fn short_timeout(tx: &mut wrapt_db::Tx) {
    query("SET LOCAL lock_timeout = '200ms'")
        .execute(&mut **tx)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_viewer_never_waits_for_the_lock_of_an_endpoint_it_cannot_read() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (hidden, _) = widget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: restricted(&[Uuid::from_u128(200)], None),
            ..new_widget("Hidden")
        },
    )
    .await;
    link_as_system(&g, new_link(a, hidden, "about"))
        .await
        .unwrap();
    let link_id = links(&g).await[0].id;
    let viewer = member(Uuid::from_u128(100), &[]);
    let holder = hold_for_update(&g, hidden).await;

    let mut tx = widgets_tx(&g, "alice").await;
    short_timeout(&mut tx).await;
    let access = || Access::Viewer(&viewer);
    // `link`: the same NotFound as for an unknown id
    let err = g
        .graph
        .link(&mut tx, access(), new_link(a, hidden, "about"))
        .await
        .unwrap_err();
    let unknown = g
        .graph
        .link(&mut tx, access(), new_link(a, Uuid::now_v7(), "about"))
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), unknown.to_string());
    assert!(matches!(err, GraphError::NotFound), "{err}");
    // `unlink` and `unlink_by_id`: the same Ok(false) / NotFound as for unknown ones
    let key = key_of(&new_link(a, hidden, "about"));
    let err = g.graph.unlink(&mut tx, access(), key).await.unwrap_err();
    assert!(matches!(err, GraphError::NotFound), "{err}");
    assert!(
        !g.graph
            .unlink_by_id(&mut tx, access(), link_id)
            .await
            .unwrap()
    );
    drop(tx);
    holder.rollback().await.unwrap();
    assert_eq!(link_count(&g).await, 1);
}
