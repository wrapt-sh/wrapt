//! Mentions (plan T11). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use rstest::rstest;
use sqlx::query_as;
use support::write::{
    clone_graph, external, gadget, gadget_with, new_gadget, new_widget, restricted, set_state,
    wait_for_lock_waiter, wait_for_lock_waiters, widget, widget_with,
};
use support::{GraphDb, gadgets_tx, graph_db, principal, user_id, widgets_tx};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Principal, Role};
use wrapt_core::refs::{HumanKey, Ref};
use wrapt_graph::{
    Access, Acl, AliasReason, EntityMetaPatch, GraphError, GraphEvent, LinkDirection, LinksQuery,
    NewChild, NewEntity,
};

type MentionRow = (Uuid, String, String);

/// `(to, anchor_key, source)` of the mention links of `from`, ordered.
async fn mention_links(g: &GraphDb, from: Uuid) -> Vec<MentionRow> {
    query_as(
        "SELECT to_id, anchor_key, source FROM graph.link \
         WHERE from_id = $1 AND kind = 'mentions' ORDER BY source, to_id, anchor_key",
    )
    .bind(from)
    .fetch_all(g.test.admin())
    .await
    .unwrap()
}

fn r(s: &str) -> Ref {
    s.parse().unwrap()
}

async fn sync(
    g: &GraphDb,
    access: Access<'_>,
    from: Uuid,
    field: &str,
    markdown: &str,
) -> Result<wrapt_graph::MentionDiff, GraphError> {
    let mut tx = widgets_tx(g, "alice").await;
    let out = g
        .graph
        .sync_mentions_in_markdown(&mut tx, access, from, field, markdown)
        .await;
    if out.is_ok() {
        tx.commit().await.unwrap();
    }
    out
}

fn member(classes: &[DataClass]) -> Principal {
    principal(Role::Member, &[Uuid::from_u128(1)], classes)
}

#[tokio::test]
async fn markdown_mentions_create_exactly_the_expected_links() {
    let g = graph_db().await;
    let (w1, k1) = widget(&g, "Target").await;
    let (from, _) = widget(&g, "Source").await;
    let (w3, k3) = widget(&g, "In code").await;
    let (g1, kg1) = gadget(&g, "Gadget one").await;
    let (g2, kg2) = gadget(&g, "Gadget two").await;
    g.sink.take();

    let text = format!("See {k1}, [[{kg1}]], {kg2} bare, `{k3}` in code, [[WG-404]], {k1}@01:40");
    let diff = sync(&g, Access::System, from, "body", &text).await.unwrap();
    assert_eq!((diff.added, diff.removed), (3, 0));
    let mut expected = vec![
        (w1, String::new(), "mention:body".to_owned()),
        (w1, "t:100".to_owned(), "mention:body".to_owned()),
        (g1, String::new(), "mention:body".to_owned()),
    ];
    expected.sort();
    assert_eq!(mention_links(&g, from).await, expected);
    assert!(!expected.iter().any(|(to, _, _)| *to == g2 || *to == w3));

    // the link row: kind, creator and the stored anchor
    let (kind, by, anchor): (String, Uuid, Option<serde_json::Value>) = query_as(
        "SELECT kind, created_by, anchor FROM graph.link WHERE to_id = $1 AND anchor_key = 't:100'",
    )
    .bind(w1)
    .fetch_one(g.test.admin())
    .await
    .unwrap();
    assert_eq!(kind, "mentions");
    assert_eq!(by, user_id("alice").as_uuid());
    assert_eq!(anchor, Some(serde_json::json!({"t": 100})));

    // one LinkCreated per new link, nothing else
    let events = g.sink.take();
    assert_eq!(events.len(), 3);
    assert!(events.iter().all(|e| matches!(
        e,
        GraphEvent::LinkCreated { from: f, kind, source, .. }
            if *f == from && kind == "mentions" && source == "mention:body"
    )));

    // an identical second call changes nothing and emits nothing
    let diff = sync(&g, Access::System, from, "body", &text).await.unwrap();
    assert_eq!((diff.added, diff.removed), (0, 0));
    assert_eq!(g.sink.take(), vec![]);
}

#[tokio::test]
async fn editing_the_text_adds_and_removes_exactly_the_difference() {
    let g = graph_db().await;
    let (a, ka) = widget(&g, "A").await;
    let (b, kb) = widget(&g, "B").await;
    let (c, kc) = widget(&g, "C").await;
    let (from, _) = widget(&g, "Source").await;
    sync(&g, Access::System, from, "body", &format!("{ka} {kb}"))
        .await
        .unwrap();
    g.sink.take();

    let diff = sync(&g, Access::System, from, "body", &format!("{kb} {kc}"))
        .await
        .unwrap();
    assert_eq!((diff.added, diff.removed), (1, 1));
    let tos: Vec<Uuid> = mention_links(&g, from)
        .await
        .into_iter()
        .map(|m| m.0)
        .collect();
    let mut want = vec![b, c];
    want.sort();
    assert_eq!(tos, want);
    let events = g.sink.take();
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, GraphEvent::LinkCreated { to, .. } if *to == c))
    );
    assert!(events.iter().any(
        |e| matches!(e, GraphEvent::LinkDeleted { to, source, .. } if *to == a && source == "mention:body")
    ));

    // emptying the text removes everything
    let diff = sync(&g, Access::System, from, "body", "nothing here")
        .await
        .unwrap();
    assert_eq!((diff.added, diff.removed), (0, 2));
    assert_eq!(mention_links(&g, from).await, vec![]);
}

#[tokio::test]
async fn two_fields_of_one_entity_are_independent() {
    let g = graph_db().await;
    let (a, ka) = widget(&g, "A").await;
    let (b, kb) = widget(&g, "B").await;
    let (from, _) = widget(&g, "Source").await;
    sync(&g, Access::System, from, "title", &ka.to_string())
        .await
        .unwrap();
    sync(&g, Access::System, from, "body", &format!("{ka} {kb}"))
        .await
        .unwrap();
    sync(&g, Access::System, from, "body", &kb.to_string())
        .await
        .unwrap();
    let links = mention_links(&g, from).await;
    assert!(links.contains(&(a, String::new(), "mention:title".into())));
    assert!(links.contains(&(b, String::new(), "mention:body".into())));
    assert_eq!(links.len(), 2);
}

#[tokio::test]
async fn children_externals_aliases_and_merged_targets_resolve_to_their_entity() {
    let g = graph_db().await;
    let (parent, kp) = widget(&g, "Parent").await;
    let (from, _) = widget(&g, "Source").await;
    let child = Uuid::now_v7();
    let mut tx = widgets_tx(&g, "alice").await;
    let (_, ck) = g
        .graph
        .register_child(
            &mut tx,
            NewChild {
                id: child,
                parent,
                kind: "part".into(),
                title: "Part".into(),
                chip_state: None,
                acl: wrapt_graph::Acl::org(),
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let account = external(&g, "acct_1").await;
    let (old, k_old) = gadget(&g, "Old").await;
    let (new, _) = gadget(&g, "New").await;
    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph.merge(&mut tx, old, new).await.unwrap();
    g.graph
        .add_alias(
            &mut tx,
            "ENG-9".parse::<HumanKey>().unwrap(),
            new,
            AliasReason::Imported,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let text = format!("[[{kp}/{ck}]] [[gx:acct_1]] [[{k_old}]] [[ENG-9]] [[ENG-10]]");
    sync(&g, Access::System, from, "body", &text).await.unwrap();
    let mut want = vec![
        (child, String::new(), "mention:body".to_owned()),
        (account, String::new(), "mention:body".to_owned()),
        (new, String::new(), "mention:body".to_owned()),
    ];
    want.sort();
    assert_eq!(
        mention_links(&g, from).await,
        want,
        "merged key and alias give one link"
    );
}

#[tokio::test]
async fn self_mentions_and_inactive_targets_are_ignored_and_deleted_ones_keep_their_link() {
    let g = graph_db().await;
    let (from, kf) = widget(&g, "Source").await;
    let (t, kt) = widget(&g, "Target").await;
    let (gone, kg) = widget(&g, "Gone").await;
    set_state(&g, gone, "deleted", None).await;
    let (erased, ke) = widget(&g, "Erased").await;
    set_state(&g, erased, "erased", None).await;
    sync(
        &g,
        Access::System,
        from,
        "body",
        &format!("{kf} {kg} {ke} {kt}"),
    )
    .await
    .unwrap();
    assert_eq!(
        mention_links(&g, from).await,
        vec![(t, String::new(), "mention:body".to_owned())]
    );

    // a link whose target is deleted afterwards stays while the text still mentions it
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph.delete(&mut tx, t).await.unwrap();
    tx.commit().await.unwrap();
    let diff = sync(&g, Access::System, from, "body", &kt.to_string())
        .await
        .unwrap();
    assert_eq!((diff.added, diff.removed), (0, 0));
    assert_eq!(mention_links(&g, from).await.len(), 1);
    // and goes when the text no longer mentions it
    sync(&g, Access::System, from, "body", "").await.unwrap();
    assert_eq!(mention_links(&g, from).await, vec![]);
}

#[tokio::test]
async fn the_source_entity_must_exist_and_not_be_gone_and_the_field_must_be_valid() {
    let g = graph_db().await;
    let (from, _) = widget(&g, "Source").await;
    let err = sync(&g, Access::System, Uuid::now_v7(), "body", "")
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotFound), "{err}");
    let err = sync(&g, Access::System, from, "Bad Field", "")
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::Invalid(_)), "{err}");
    for state in ["erased", "purged"] {
        set_state(&g, from, state, None).await;
        let err = sync(&g, Access::System, from, "body", "")
            .await
            .unwrap_err();
        assert!(matches!(err, GraphError::InvalidState(_)), "{state}: {err}");
    }
}

#[tokio::test]
async fn an_unreadable_target_is_not_linked_and_a_less_privileged_resave_keeps_the_link() {
    let g = graph_db().await;
    let (from, _) = widget(&g, "Source").await;
    let (open, k_open) = gadget(&g, "Open").await;
    let (_, k_secret) = gadget_with(
        &g,
        NewEntity {
            acl: restricted(&[], None),
            ..new_gadget("Restricted")
        },
    )
    .await;
    let (classed, k_classed) = gadget_with(
        &g,
        NewEntity {
            acl: wrapt_graph::Acl {
                data_class: Some(DataClass::CrmPii),
                ..wrapt_graph::Acl::org()
            },
            ..new_gadget("Classed")
        },
    )
    .await;
    let (a, b) = (member(&[DataClass::CrmPii]), member(&[]));
    let text = format!("{k_open} [[{k_secret}]] [[{k_classed}]]");

    // viewer B cannot read the restricted or the classed target: not linked
    sync(&g, Access::Viewer(&b), from, "body", &text)
        .await
        .unwrap();
    assert_eq!(
        mention_links(&g, from).await,
        vec![] as Vec<MentionRow>,
        "GD has no auto-detect: only the explicit refs count"
    );
    sync(
        &g,
        Access::Viewer(&b),
        from,
        "body",
        &format!("[[{k_open}]] [[{k_secret}]] [[{k_classed}]]"),
    )
    .await
    .unwrap();
    assert_eq!(
        mention_links(&g, from).await,
        vec![(open, String::new(), "mention:body".to_owned())]
    );

    // F-1: viewer A (with the class) links the classed target
    let full = format!("[[{k_open}]] [[{k_classed}]]");
    sync(&g, Access::Viewer(&a), from, "body", &full)
        .await
        .unwrap();
    let mut want = vec![
        (open, String::new(), "mention:body".to_owned()),
        (classed, String::new(), "mention:body".to_owned()),
    ];
    want.sort();
    assert_eq!(mention_links(&g, from).await, want);
    // viewer B re-saves the same text: the link B cannot see survives
    let diff = sync(&g, Access::Viewer(&b), from, "body", &full)
        .await
        .unwrap();
    assert_eq!((diff.added, diff.removed), (0, 0));
    assert_eq!(mention_links(&g, from).await, want);
    // B removes the mention: B cannot read the classed target, so its link stays
    let diff = sync(
        &g,
        Access::Viewer(&b),
        from,
        "body",
        &format!("[[{k_open}]]"),
    )
    .await
    .unwrap();
    assert_eq!((diff.added, diff.removed), (0, 0));
    assert_eq!(mention_links(&g, from).await, want);
}

#[tokio::test]
async fn a_ref_through_a_merged_loser_the_viewer_cannot_see_is_not_linked() {
    let g = graph_db().await;
    let (from, _) = widget(&g, "Source").await;
    // GD-1: a restricted loser merged into GD-2, which everybody can read
    let (loser, k_loser) = gadget_with(
        &g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_gadget("Hidden duplicate")
        },
    )
    .await;
    let (survivor, _) = gadget(&g, "Survivor").await;
    let (visible_loser, k_visible_loser) = gadget(&g, "Visible duplicate").await;
    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph.merge(&mut tx, loser, survivor).await.unwrap();
    g.graph
        .merge(&mut tx, visible_loser, survivor)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let a_member = member(&[]);

    // the viewer cannot see the loser exist: no link, as `resolve` says unavailable
    let out = sync(
        &g,
        Access::Viewer(&a_member),
        from,
        "body",
        &format!("[[{k_loser}]]"),
    )
    .await
    .unwrap();
    assert_eq!((out.added, out.removed), (0, 0));
    assert_eq!(mention_links(&g, from).await, vec![] as Vec<MentionRow>);
    let mut tx = widgets_tx(&g, "alice").await;
    let resolved = g
        .graph
        .resolve_one(&mut tx, &a_member, &r(&k_loser.to_string()))
        .await
        .unwrap();
    assert_eq!(resolved.state, wrapt_graph::ResolveState::Unavailable);
    drop(tx);

    // a loser the viewer can see links to the survivor
    sync(
        &g,
        Access::Viewer(&a_member),
        from,
        "body",
        &format!("[[{k_visible_loser}]]"),
    )
    .await
    .unwrap();
    let want = vec![(survivor, String::new(), "mention:body".to_owned())];
    assert_eq!(mention_links(&g, from).await, want);

    // the hidden loser's mention behaves as an unknown ref: it does not justify the existing link
    let diff = sync(
        &g,
        Access::Viewer(&a_member),
        from,
        "body",
        &format!("[[{k_loser}]]"),
    )
    .await
    .unwrap();
    assert_eq!((diff.added, diff.removed), (0, 1));
    assert_eq!(mention_links(&g, from).await, vec![] as Vec<MentionRow>);
}

/// The ids of the entities that link to `target` as `viewer` sees them.
async fn visible_sources(g: &GraphDb, viewer: &Principal, target: Uuid) -> Vec<Uuid> {
    let mut tx = widgets_tx(g, "alice").await;
    let page = g
        .graph
        .links(
            &mut tx,
            viewer,
            target,
            &LinksQuery {
                direction: LinkDirection::In,
                ..LinksQuery::default()
            },
        )
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let mut ids: Vec<Uuid> = page.items.iter().map(|i| i.other.id).collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn a_hidden_merged_loser_is_indistinguishable_from_an_unknown_ref_for_a_viewer() {
    let g = graph_db().await;
    let (from_hidden, _) = widget(&g, "Source one").await;
    let (from_unknown, _) = widget(&g, "Source two").await;
    // private GD-1 merged into public GD-2
    let (loser, k_loser) = gadget_with(
        &g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_gadget("Hidden duplicate")
        },
    )
    .await;
    let (survivor, k_survivor) = gadget(&g, "Survivor").await;
    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph.merge(&mut tx, loser, survivor).await.unwrap();
    tx.commit().await.unwrap();
    let viewer = member(&[]);
    let unknown = "GD-9999";

    // identical starting links: both sources mention the survivor directly
    for from in [from_hidden, from_unknown] {
        sync(
            &g,
            Access::Viewer(&viewer),
            from,
            "body",
            &format!("[[{k_survivor}]]"),
        )
        .await
        .unwrap();
    }
    let both = {
        let mut v = vec![from_hidden, from_unknown];
        v.sort();
        v
    };
    assert_eq!(visible_sources(&g, &viewer, survivor).await, both);

    let with_loser = sync(
        &g,
        Access::Viewer(&viewer),
        from_hidden,
        "body",
        &format!("[[{k_loser}]]"),
    )
    .await
    .unwrap();
    let with_unknown = sync(
        &g,
        Access::Viewer(&viewer),
        from_unknown,
        "body",
        &format!("[[{unknown}]]"),
    )
    .await
    .unwrap();
    assert_eq!(with_loser, with_unknown);
    assert_eq!((with_loser.added, with_loser.removed), (0, 1));
    // what the viewer sees afterwards is identical: neither source links to the survivor now
    assert_eq!(
        visible_sources(&g, &viewer, survivor).await,
        vec![] as Vec<Uuid>
    );
    assert_eq!(
        mention_links(&g, from_hidden).await,
        mention_links(&g, from_unknown).await
    );
}

#[tokio::test]
async fn a_hidden_loser_ref_to_an_unreadable_survivor_keeps_its_invisible_link() {
    let g = graph_db().await;
    let (from, _) = widget(&g, "Source").await;
    let private = || NewEntity {
        acl: restricted(&[Uuid::from_u128(7)], None),
        ..new_gadget("Private")
    };
    let (loser, k_loser) = gadget_with(&g, private()).await;
    let (survivor, k_survivor) = gadget_with(&g, private()).await;
    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph.merge(&mut tx, loser, survivor).await.unwrap();
    tx.commit().await.unwrap();
    sync(
        &g,
        Access::System,
        from,
        "body",
        &format!("[[{k_survivor}]]"),
    )
    .await
    .unwrap();
    let want = vec![(survivor, String::new(), "mention:body".to_owned())];
    assert_eq!(mention_links(&g, from).await, want);
    // the viewer sees nothing either way, so the link is not lost to a text they cannot judge
    let diff = sync(
        &g,
        Access::Viewer(&member(&[])),
        from,
        "body",
        &format!("[[{k_loser}]]"),
    )
    .await
    .unwrap();
    assert_eq!((diff.added, diff.removed), (0, 0));
    assert_eq!(mention_links(&g, from).await, want);
}

#[tokio::test]
async fn changing_only_the_anchor_of_an_unreadable_target_keeps_its_link() {
    let g = graph_db().await;
    let (from, _) = widget(&g, "Source").await;
    let (classed, k_classed) = gadget_with(
        &g,
        NewEntity {
            acl: wrapt_graph::Acl {
                data_class: Some(DataClass::CrmPii),
                ..wrapt_graph::Acl::org()
            },
            ..new_gadget("Classed")
        },
    )
    .await;
    let with_class = member(&[DataClass::CrmPii]);
    let without = member(&[]);
    let diff = sync(
        &g,
        Access::Viewer(&with_class),
        from,
        "body",
        &format!("[[{k_classed}]]"),
    )
    .await
    .unwrap();
    assert_eq!((diff.added, diff.removed), (1, 0));
    let want = vec![(classed, String::new(), "mention:body".to_owned())];
    assert_eq!(mention_links(&g, from).await, want);

    // B cannot read the target and only moves the anchor: the link stays, nothing is counted
    let diff = sync(
        &g,
        Access::Viewer(&without),
        from,
        "body",
        &format!("[[{k_classed}@30s]]"),
    )
    .await
    .unwrap();
    assert_eq!((diff.added, diff.removed), (0, 0));
    assert_eq!(mention_links(&g, from).await, want);
}

#[tokio::test]
async fn re_mentioning_a_deleted_target_with_a_new_anchor_keeps_its_link() {
    let g = graph_db().await;
    let (from, _) = widget(&g, "Source").await;
    let (target, k_target) = gadget(&g, "Target").await;
    sync(&g, Access::System, from, "body", &format!("[[{k_target}]]"))
        .await
        .unwrap();
    let want = vec![(target, String::new(), "mention:body".to_owned())];
    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph.delete(&mut tx, target).await.unwrap();
    tx.commit().await.unwrap();

    let diff = sync(
        &g,
        Access::System,
        from,
        "body",
        &format!("[[{k_target}@30s]]"),
    )
    .await
    .unwrap();
    assert_eq!((diff.added, diff.removed), (0, 0));
    assert_eq!(mention_links(&g, from).await, want);
    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph.restore(&mut tx, target).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(mention_links(&g, from).await, want);
}

#[tokio::test]
async fn a_viewer_must_be_able_to_read_the_source_entity() {
    let g = graph_db().await;
    let (target, k_target) = widget(&g, "Target").await;
    let (from, _) = widget_with(
        &g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_widget("Private source")
        },
    )
    .await;
    // an existing link written by someone who can read the source
    sync(&g, Access::System, from, "body", &k_target.to_string())
        .await
        .unwrap();
    g.sink.take();
    let stranger = member(&[]);
    for text in [String::new(), k_target.to_string()] {
        let err = sync(&g, Access::Viewer(&stranger), from, "body", &text)
            .await
            .unwrap_err();
        assert!(matches!(err, GraphError::NotFound), "{err}");
    }
    assert_eq!(
        mention_links(&g, from).await,
        vec![(target, String::new(), "mention:body".to_owned())]
    );
    assert_eq!(g.sink.take(), vec![]);
    // a state check never runs first: an erased source is NotFound too
    set_state(&g, from, "erased", None).await;
    let err = sync(&g, Access::Viewer(&stranger), from, "body", "")
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotFound), "{err}");
}

#[tokio::test]
async fn a_viewer_who_cannot_read_the_source_gets_not_found_without_waiting_for_its_lock() {
    let g = graph_db().await;
    let (from, _) = widget_with(
        &g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_widget("Private source")
        },
    )
    .await;
    // another transaction holds the row lock
    let mut holder = g.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM graph.entity WHERE id = $1 FOR UPDATE")
        .bind(from)
        .execute(&mut *holder)
        .await
        .unwrap();

    let mut tx = widgets_tx(&g, "alice").await;
    sqlx::query("SET LOCAL lock_timeout = '200ms'")
        .execute(&mut *tx)
        .await
        .unwrap();
    let err = g
        .graph
        .sync_mentions_in_markdown(&mut tx, Access::Viewer(&member(&[])), from, "body", "")
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotFound), "{err}");
    holder.rollback().await.unwrap();
}

/// Counts, events and changes coincide: the diff counts only links to targets the viewer can
/// read, which are all the links a viewer's sync creates, deletes or announces.
#[tokio::test]
async fn the_diff_counts_only_links_to_targets_the_viewer_can_read() {
    let g = graph_db().await;
    let (from, _) = widget(&g, "Source").await;
    let (_, k_open) = gadget(&g, "Open").await;
    let (_, k_classed) = gadget_with(
        &g,
        NewEntity {
            acl: wrapt_graph::Acl {
                data_class: Some(DataClass::CrmPii),
                ..wrapt_graph::Acl::org()
            },
            ..new_gadget("Classed")
        },
    )
    .await;
    let text = format!("[[{k_open}]] [[{k_classed}]]");
    sync(
        &g,
        Access::Viewer(&member(&[DataClass::CrmPii])),
        from,
        "body",
        &text,
    )
    .await
    .unwrap();
    assert_eq!(mention_links(&g, from).await.len(), 2);
    g.sink.take();

    // clearing the text as a viewer without the class removes the open link only; the classed
    // link is left in place, so the count and the events cover the same single link
    let diff = sync(&g, Access::Viewer(&member(&[])), from, "body", "")
        .await
        .unwrap();
    assert_eq!((diff.added, diff.removed), (0, 1));
    assert_eq!(mention_links(&g, from).await.len(), 1);
    assert_eq!(g.sink.take().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_syncs_of_one_field_end_with_the_later_committers_set() {
    let g = graph_db().await;
    let (from, _) = widget(&g, "Source").await;
    let (_, ka) = widget(&g, "A").await;
    let (b, kb) = widget(&g, "B").await;

    let mut tx1 = widgets_tx(&g, "alice").await;
    g.graph
        .sync_mentions_in_markdown(&mut tx1, Access::System, from, "body", &ka.to_string())
        .await
        .unwrap();
    let mut tx2 = widgets_tx(&g, "bob").await;
    let graph = clone_graph(&g);
    let second = tokio::spawn(async move {
        graph
            .sync_mentions_in_markdown(&mut tx2, Access::System, from, "body", &kb.to_string())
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
    assert_eq!(
        mention_links(&g, from).await,
        vec![(b, String::new(), "mention:body".to_owned())]
    );
}

#[rstest]
#[case("merged")]
#[case("purged")]
#[case("erased")]
#[case("deleted")]
#[case("deleted-then-merged")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_mentions_waits_for_a_concurrent_lifecycle_change_of_the_target(#[case] op: &str) {
    let g = graph_db().await;
    let (from, _) = widget(&g, "Source").await;
    let (b, kb) = widget(&g, "B").await;
    let (survivor, _) = widget(&g, "Survivor").await;
    if op == "deleted-then-merged" {
        let mut tx = widgets_tx(&g, "bob").await;
        g.graph.delete(&mut tx, b).await.unwrap();
        tx.commit().await.unwrap();
    }
    let mut changer = widgets_tx(&g, "bob").await;
    match op {
        "merged" | "deleted-then-merged" => {
            g.graph.merge(&mut changer, b, survivor).await.unwrap();
        }
        "deleted" => g.graph.delete(&mut changer, b).await.unwrap(),
        "purged" => {
            g.graph.delete(&mut changer, b).await.unwrap();
            g.graph.purge(&mut changer, b).await.unwrap();
        }
        _ => g.graph.erase(&mut changer, b).await.unwrap(),
    }
    let mut tx = widgets_tx(&g, "alice").await;
    let graph = clone_graph(&g);
    let call = tokio::spawn(async move {
        let r = graph
            .sync_mentions_in_markdown(&mut tx, Access::System, from, "body", &kb.to_string())
            .await;
        if r.is_ok() {
            tx.commit().await.unwrap();
        }
        r
    });
    wait_for_lock_waiter(g.test.admin()).await;
    assert!(!call.is_finished(), "the sync must wait for the target row");
    changer.commit().await.unwrap();
    call.await.unwrap().unwrap();
    // no mention link points at a non-live row; a merged target is followed to its survivor
    let links = mention_links(&g, from).await;
    match op {
        "merged" | "deleted-then-merged" => assert_eq!(
            links,
            vec![(survivor, String::new(), "mention:body".to_owned())]
        ),
        _ => assert_eq!(links, vec![]),
    }
}

#[tokio::test]
async fn user_mentions_add_remove_and_emit_only_for_new_pairs() {
    let g = graph_db().await;
    let (e, _) = widget(&g, "Doc").await;
    let (alice, bob, carol) = (user_id("alice"), user_id("bob"), user_id("carol"));
    let run = |users: Vec<wrapt_core::id::UserId>, field: &'static str| {
        let g = &g;
        async move {
            let mut tx = widgets_tx(g, "alice").await;
            let d = g
                .graph
                .sync_user_mentions(&mut tx, e, field, &users)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            d
        }
    };
    g.sink.take();
    let d = run(vec![alice, bob, alice], "body").await;
    assert_eq!((d.added.len(), d.removed.len()), (2, 0));
    let events = g.sink.take();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|ev| matches!(
        ev,
        GraphEvent::UserMentioned { entity_id, field, .. } if *entity_id == e && field == "body"
    )));

    // same set: nothing; bob out and carol in: one event; another field is independent
    let d = run(vec![alice, bob], "body").await;
    assert_eq!((d.added.len(), d.removed.len()), (0, 0));
    assert_eq!(g.sink.take(), vec![]);
    let d = run(vec![alice, carol], "body").await;
    assert_eq!((d.added, d.removed), (vec![carol], vec![bob]));
    assert_eq!(
        g.sink.take(),
        vec![GraphEvent::UserMentioned {
            entity_id: e,
            user_id: carol.as_uuid(),
            field: "body".into()
        }]
    );
    run(vec![bob], "title").await;
    let rows: Vec<(Uuid, String)> = query_as(
        "SELECT user_id, field FROM graph.user_mention WHERE entity_id = $1 ORDER BY field, user_id",
    )
    .bind(e)
    .fetch_all(g.test.admin())
    .await
    .unwrap();
    let mut body = vec![
        (alice.as_uuid(), "body".to_owned()),
        (carol.as_uuid(), "body".to_owned()),
    ];
    body.sort();
    body.push((bob.as_uuid(), "title".to_owned()));
    assert_eq!(rows, body);

    // an unknown entity, a bad field and a gone entity
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .sync_user_mentions(&mut tx, Uuid::now_v7(), "body", &[])
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotFound), "{err}");
    let err = g
        .graph
        .sync_user_mentions(&mut tx, e, "Bad", &[])
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::Invalid(_)), "{err}");
    drop(tx);
    set_state(&g, e, "erased", None).await;
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .sync_user_mentions(&mut tx, e, "body", &[])
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::InvalidState(_)), "{err}");
}

#[tokio::test]
async fn sync_mentions_with_explicit_refs_matches_the_markdown_entry_point() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (from, _) = widget(&g, "Source").await;
    let mut tx = widgets_tx(&g, "alice").await;
    let refs = [r("WG-1"), r("WG-1"), r("WG-1@00:05"), r("WG-99")];
    let diff = g
        .graph
        .sync_mentions(&mut tx, Access::System, from, "body", &refs)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(diff.added, 2);
    let mut want = vec![
        (a, String::new(), "mention:body".to_owned()),
        (a, "t:5".to_owned(), "mention:body".to_owned()),
    ];
    want.sort();
    assert_eq!(mention_links(&g, from).await, want);
}

/// An admin transaction holding `FOR UPDATE` on `id`, as a concurrent writer would.
async fn hold_for_update(g: &GraphDb, id: Uuid) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut holder = g.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM graph.entity WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *holder)
        .await
        .unwrap();
    holder
}

/// A sync under a 200 ms lock timeout, committed when it succeeds.
async fn sync_quickly(
    g: &GraphDb,
    viewer: &Principal,
    from: Uuid,
    text: &str,
) -> Result<wrapt_graph::MentionDiff, GraphError> {
    let mut tx = widgets_tx(g, "alice").await;
    sqlx::query("SET LOCAL lock_timeout = '200ms'")
        .execute(&mut *tx)
        .await
        .unwrap();
    let out = g
        .graph
        .sync_mentions_in_markdown(&mut tx, Access::Viewer(viewer), from, "body", text)
        .await;
    if out.is_ok() {
        tx.commit().await.unwrap();
    }
    out
}

/// Asserts the call failed with PostgreSQL's lock timeout (SQLSTATE 55P03).
fn assert_lock_timeout<T: std::fmt::Debug>(result: &Result<T, GraphError>) {
    match result {
        Err(GraphError::Db(wrapt_db::DbError::Internal { sqlstate, .. })) => {
            assert_eq!(sqlstate.as_deref(), Some("55P03"), "{result:?}");
        }
        other => panic!("expected a lock timeout (55P03), got {other:?}"),
    }
}

#[tokio::test]
async fn a_hidden_predecessor_ref_does_not_wait_for_its_survivors_lock() {
    let g = graph_db().await;
    let (from_hidden, _) = widget(&g, "Source one").await;
    let (from_unknown, _) = widget(&g, "Source two").await;
    let (loser, k_loser) = gadget_with(
        &g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_gadget("Hidden duplicate")
        },
    )
    .await;
    let (survivor, k_survivor) = gadget(&g, "Survivor").await;
    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph.merge(&mut tx, loser, survivor).await.unwrap();
    tx.commit().await.unwrap();
    let viewer = member(&[]);
    for from in [from_hidden, from_unknown] {
        sync(
            &g,
            Access::Viewer(&viewer),
            from,
            "body",
            &format!("[[{k_survivor}]]"),
        )
        .await
        .unwrap();
    }

    let holder = hold_for_update(&g, survivor).await;
    let with_loser = sync_quickly(&g, &viewer, from_hidden, &format!("[[{k_loser}]]")).await;
    let with_unknown = sync_quickly(&g, &viewer, from_unknown, "[[GD-9999]]").await;
    holder.rollback().await.unwrap();
    let with_loser = with_loser.unwrap();
    assert_eq!(with_loser, with_unknown.unwrap());
    assert_eq!((with_loser.added, with_loser.removed), (0, 1));
}

#[tokio::test]
async fn an_unreadable_target_does_not_make_a_sync_wait_for_its_lock() {
    let g = graph_db().await;
    let (from_a, _) = widget(&g, "Source one").await;
    let (from_b, _) = widget(&g, "Source two").await;
    let (_, k_readable) = gadget(&g, "Readable").await;
    let (private, k_private) = gadget_with(
        &g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_gadget("Private")
        },
    )
    .await;
    let viewer = member(&[]);
    for from in [from_a, from_b] {
        sync(
            &g,
            Access::Viewer(&viewer),
            from,
            "body",
            &format!("[[{k_readable}]]"),
        )
        .await
        .unwrap();
    }
    let holder = hold_for_update(&g, private).await;
    let with_private = sync_quickly(&g, &viewer, from_a, &format!("[[{k_private}]]")).await;
    let with_unknown = sync_quickly(&g, &viewer, from_b, "[[GD-9999]]").await;
    holder.rollback().await.unwrap();
    let with_private = with_private.unwrap();
    assert_eq!(with_private, with_unknown.unwrap());
    assert_eq!((with_private.added, with_private.removed), (0, 1));
    assert_eq!(mention_links(&g, from_a).await, vec![] as Vec<MentionRow>);
}

/// Finding A (round 4): a lifecycle change of a target that is still uncommitted must look the
/// same to a sync whatever the ref is: both wait for the source row the lifecycle function holds.
#[rstest]
#[case("erase")]
#[case("purge")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncommitted_lifecycle_change_makes_hidden_and_unknown_refs_behave_alike(
    #[case] op: &str,
) {
    let g = graph_db().await;
    let (from_hidden, _) = widget(&g, "Source one").await;
    let (from_unknown, _) = widget(&g, "Source two").await;
    let private = restricted(&[Uuid::from_u128(7)], None);
    let (loser, k_loser) = gadget_with(
        &g,
        NewEntity {
            acl: private.clone(),
            ..new_gadget("Hidden duplicate")
        },
    )
    .await;
    let (survivor, k_survivor) = gadget_with(
        &g,
        NewEntity {
            acl: private,
            ..new_gadget("Private survivor")
        },
    )
    .await;
    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph.merge(&mut tx, loser, survivor).await.unwrap();
    tx.commit().await.unwrap();
    for from in [from_hidden, from_unknown] {
        sync(
            &g,
            Access::System,
            from,
            "body",
            &format!("[[{k_survivor}]]"),
        )
        .await
        .unwrap();
    }
    if op == "purge" {
        let mut tx = gadgets_tx(&g, "alice").await;
        g.graph.delete(&mut tx, survivor).await.unwrap();
        tx.commit().await.unwrap();
    }
    let mut holder = gadgets_tx(&g, "alice").await;
    if op == "purge" {
        g.graph.purge(&mut holder, survivor).await.unwrap();
    } else {
        g.graph.erase(&mut holder, survivor).await.unwrap();
    }
    let viewer = member(&[]);
    let with_loser = sync_quickly(&g, &viewer, from_hidden, &format!("[[{k_loser}]]")).await;
    let with_unknown = sync_quickly(&g, &viewer, from_unknown, "[[GD-9999]]").await;
    holder.commit().await.unwrap();
    assert_lock_timeout(&with_loser);
    assert_lock_timeout(&with_unknown);
}

/// Round 5: under a viewer, a link to a target the viewer cannot read is never deleted, so the
/// link set after a save, and with it the later lock footprint, does not depend on hidden refs.
#[rstest]
#[case("erase")]
#[case("purge")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_save_leaves_the_same_links_whether_the_ref_is_hidden_or_unknown(
    #[case] op: &str,
) {
    let g = graph_db().await;
    let (from_hidden, _) = widget(&g, "Source one").await;
    let (from_unknown, _) = widget(&g, "Source two").await;
    let private = restricted(&[Uuid::from_u128(7)], None);
    let (loser, k_loser) = gadget_with(
        &g,
        NewEntity {
            acl: private.clone(),
            ..new_gadget("Hidden duplicate")
        },
    )
    .await;
    let (survivor, k_survivor) = gadget_with(
        &g,
        NewEntity {
            acl: private,
            ..new_gadget("Private survivor")
        },
    )
    .await;
    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph.merge(&mut tx, loser, survivor).await.unwrap();
    tx.commit().await.unwrap();
    for from in [from_hidden, from_unknown] {
        sync(
            &g,
            Access::System,
            from,
            "body",
            &format!("[[{k_survivor}]]"),
        )
        .await
        .unwrap();
    }
    let viewer = member(&[]);
    let hidden = sync(
        &g,
        Access::Viewer(&viewer),
        from_hidden,
        "body",
        &format!("[[{k_loser}]]"),
    )
    .await
    .unwrap();
    let unknown = sync(
        &g,
        Access::Viewer(&viewer),
        from_unknown,
        "body",
        "[[GD-9999]]",
    )
    .await
    .unwrap();
    assert_eq!(hidden, unknown);
    assert_eq!((hidden.added, hidden.removed), (0, 0));
    let want = vec![(survivor, String::new(), "mention:body".to_owned())];
    assert_eq!(mention_links(&g, from_hidden).await, want);
    assert_eq!(mention_links(&g, from_unknown).await, want);

    if op == "purge" {
        let mut tx = gadgets_tx(&g, "alice").await;
        g.graph.delete(&mut tx, survivor).await.unwrap();
        tx.commit().await.unwrap();
    }
    let mut holder = gadgets_tx(&g, "alice").await;
    if op == "purge" {
        g.graph.purge(&mut holder, survivor).await.unwrap();
    } else {
        g.graph.erase(&mut holder, survivor).await.unwrap();
    }
    let first = sync_quickly(&g, &viewer, from_hidden, "").await;
    let second = sync_quickly(&g, &viewer, from_unknown, "").await;
    holder.commit().await.unwrap();
    assert_lock_timeout(&first);
    assert_lock_timeout(&second);
}

/// Round 5: a viewer re-saving text that no longer mentions an unreadable target leaves its
/// link; a system sync of the same text removes it.
#[tokio::test]
async fn a_viewer_never_deletes_a_link_to_an_unreadable_target_but_a_system_sync_does() {
    let g = graph_db().await;
    let (from, _) = widget(&g, "Source").await;
    let (secret, k_secret) = gadget_with(
        &g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_gadget("Restricted")
        },
    )
    .await;
    sync(&g, Access::System, from, "body", &format!("[[{k_secret}]]"))
        .await
        .unwrap();
    let want = vec![(secret, String::new(), "mention:body".to_owned())];
    let viewer = member(&[]);
    for text in ["", "no mentions here", "[[GD-9999]]"] {
        let diff = sync(&g, Access::Viewer(&viewer), from, "body", text)
            .await
            .unwrap();
        assert_eq!((diff.added, diff.removed), (0, 0), "{text}");
        assert_eq!(mention_links(&g, from).await, want, "{text}");
    }
    let diff = sync(&g, Access::System, from, "body", "").await.unwrap();
    assert_eq!((diff.added, diff.removed), (0, 1));
    assert_eq!(mention_links(&g, from).await, vec![] as Vec<MentionRow>);
}

/// Finding B (round 4): a merge of a kept target must not slip between a sync's reads and its
/// delete; the link ends up on the survivor. "Kept" means a mentioned target that is deleted or
/// was live but unreadable at the first read; links to targets the viewer cannot read that the
/// text does not mention are "left alone" instead.
#[rstest]
#[case(false)]
#[case(true)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_of_a_kept_target_waits_for_the_sync_and_the_link_follows_it(
    #[case] unreadable: bool,
) {
    let g = graph_db().await;
    let (a, _) = widget(&g, "Source").await;
    let acl = if unreadable {
        restricted(&[Uuid::from_u128(7)], None)
    } else {
        Acl::org()
    };
    let (d, kd) = gadget_with(
        &g,
        NewEntity {
            acl,
            ..new_gadget("Kept target")
        },
    )
    .await;
    let (w, _) = gadget(&g, "Winner").await;
    let (b, kb) = gadget(&g, "Other").await;
    sync(&g, Access::System, a, "body", &format!("[[{kd}]]"))
        .await
        .unwrap();
    assert_eq!(mention_links(&g, a).await.len(), 1);
    if !unreadable {
        let mut tx = gadgets_tx(&g, "alice").await;
        g.graph.delete(&mut tx, d).await.unwrap();
        tx.commit().await.unwrap();
    }
    let viewer = member(&[]);
    let holder = hold_for_update(&g, b).await;
    let text = format!("[[{kd}]] [[{kb}]]");
    let graph = clone_graph(&g);
    let mut tx = widgets_tx(&g, "alice").await;
    let syncing = tokio::spawn(async move {
        let access = if unreadable {
            Access::Viewer(&viewer)
        } else {
            Access::System
        };
        graph
            .sync_mentions_in_markdown(&mut tx, access, a, "body", &text)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    });
    wait_for_lock_waiter(g.test.admin()).await;
    let graph = clone_graph(&g);
    let mut mtx = gadgets_tx(&g, "bob").await;
    let merging = tokio::spawn(async move {
        graph.merge(&mut mtx, d, w).await.unwrap();
        mtx.commit().await.unwrap();
    });
    // the merge waits for the source row the sync holds
    wait_for_lock_waiters(g.test.admin(), 2).await;
    assert!(!syncing.is_finished() && !merging.is_finished());
    holder.rollback().await.unwrap();
    syncing.await.unwrap();
    merging.await.unwrap();
    let links = mention_links(&g, a).await;
    assert!(
        links.contains(&(w, String::new(), "mention:body".to_owned())),
        "{links:?}"
    );
    assert!(links.iter().all(|l| l.0 != d), "{links:?}");
}

/// Round-4 F-15: a stale link that a concurrent writer re-pointed while the sync waited for its
/// row is left alone and not announced.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_delete_leaves_a_link_that_no_longer_points_where_it_was_decided() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "Source").await;
    let (_, k1) = widget(&g, "First").await;
    let (t2, _) = widget(&g, "Second").await;
    sync(&g, Access::System, a, "body", &k1.to_string())
        .await
        .unwrap();
    let link: Uuid = sqlx::query_scalar("SELECT id FROM graph.link WHERE from_id = $1")
        .bind(a)
        .fetch_one(g.test.admin())
        .await
        .unwrap();
    let mut holder = g.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM graph.link WHERE id = $1 FOR UPDATE")
        .bind(link)
        .execute(&mut *holder)
        .await
        .unwrap();
    g.sink.take();
    let graph = clone_graph(&g);
    let mut tx = widgets_tx(&g, "alice").await;
    let syncing = tokio::spawn(async move {
        let diff = graph
            .sync_mentions_in_markdown(&mut tx, Access::System, a, "body", "")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        diff
    });
    wait_for_lock_waiter(g.test.admin()).await;
    sqlx::query("UPDATE graph.link SET to_id = $2 WHERE id = $1")
        .bind(link)
        .bind(t2)
        .execute(&mut *holder)
        .await
        .unwrap();
    holder.commit().await.unwrap();
    let diff = syncing.await.unwrap();
    assert_eq!((diff.added, diff.removed), (0, 0));
    assert_eq!(
        mention_links(&g, a).await,
        vec![(t2, String::new(), "mention:body".to_owned())]
    );
    assert_eq!(g.sink.take(), vec![]);
}

/// Round-6 F-24: a mentioned target that is unreadable at the first read but opens to the viewer
/// before the stale filter's second read keeps its link; the sync must not delete it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mentioned_target_that_opens_to_the_viewer_mid_call_keeps_its_link() {
    let g = graph_db().await;
    let (from, _) = widget(&g, "Source").await;
    let (t, kt) = gadget_with(
        &g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_gadget("Opens later")
        },
    )
    .await;
    let (r_id, kr) = gadget(&g, "Readable").await;
    sync(&g, Access::System, from, "body", &format!("[[{kt}]]"))
        .await
        .unwrap();
    let want = vec![(t, String::new(), "mention:body".to_owned())];
    assert_eq!(mention_links(&g, from).await, want);
    g.sink.take();

    // R is held, so the viewer's sync blocks after its first plain read, which saw T unreadable
    let holder = hold_for_update(&g, r_id).await;
    let viewer = member(&[]);
    let graph = clone_graph(&g);
    let mut tx = widgets_tx(&g, "alice").await;
    let text = format!("[[{kt}]] [[{kr}]]");
    let syncing = tokio::spawn(async move {
        let diff = graph
            .sync_mentions_in_markdown(&mut tx, Access::Viewer(&viewer), from, "body", &text)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        diff
    });
    wait_for_lock_waiter(g.test.admin()).await;
    let mut open = gadgets_tx(&g, "bob").await;
    g.graph
        .update_entity(
            &mut open,
            t,
            EntityMetaPatch {
                acl: Some(Acl::org()),
                ..EntityMetaPatch::default()
            },
        )
        .await
        .unwrap();
    open.commit().await.unwrap();
    holder.rollback().await.unwrap();
    let diff = syncing.await.unwrap();

    assert_eq!(diff.removed, 0, "{diff:?}");
    let links = mention_links(&g, from).await;
    assert!(
        links.contains(&want[0]),
        "the link to T was deleted: {links:?}"
    );
}
