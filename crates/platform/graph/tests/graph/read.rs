//! Links listing (plan T14). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::HashSet;

use sqlx::query;
use support::write::{
    gadget, gadget_with, new_gadget, new_widget, restricted, widget, widget_with,
};
use support::{GraphDb, graph_db, principal, user_id, widgets_tx};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Principal, Role};
use wrapt_core::refs::{Anchor, Prefix, Ref};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_graph::{
    Access, Acl, EntityState, GraphError, LinkCursor, LinkDirection, LinkItem, LinkSource,
    LinksPage, LinksQuery, NewEntity, NewLink,
};

fn viewer(role: Role, classes: &[DataClass]) -> Principal {
    principal(role, &[Uuid::from_u128(1)], classes)
}

fn member() -> Principal {
    viewer(Role::Member, &[])
}

fn admin() -> Principal {
    viewer(Role::Admin, &[])
}

fn q(direction: LinkDirection) -> LinksQuery {
    LinksQuery {
        direction,
        ..LinksQuery::default()
    }
}

async fn list(
    g: &GraphDb,
    v: &Principal,
    target: Uuid,
    query: &LinksQuery,
) -> Result<LinksPage, GraphError> {
    let mut tx = widgets_tx(g, "alice").await;
    let out = g.graph.links(&mut tx, v, target, query).await;
    tx.rollback().await.unwrap();
    out
}

async fn link(g: &GraphDb, from: Uuid, to: Uuid, kind: &str) -> bool {
    link_with(g, from, to, kind, None).await
}

async fn link_with(g: &GraphDb, from: Uuid, to: Uuid, kind: &str, anchor: Option<Anchor>) -> bool {
    let mut tx = widgets_tx(g, "alice").await;
    let created = g
        .graph
        .link(
            &mut tx,
            Access::System,
            NewLink {
                from,
                to,
                kind: kind.into(),
                source: LinkSource::User,
                anchor,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    created
}

fn others(page: &LinksPage) -> Vec<Uuid> {
    page.items.iter().map(|i| i.other.id).collect()
}

fn set(ids: &[Uuid]) -> HashSet<Uuid> {
    ids.iter().copied().collect()
}

struct Fix {
    target: Uuid,
    out_widget: Uuid,
    out_gadget: Uuid,
    in_widget: Uuid,
    sym_widget: Uuid,
}

/// WG-1 is the target: it blocks WG-2 and GD-1, WG-3 blocks it, and it relates to WG-4.
async fn fixture(g: &GraphDb) -> Fix {
    let (target, _) = widget(g, "Target").await;
    let (out_widget, _) = widget(g, "Blocked widget").await;
    let (out_gadget, _) = gadget(g, "Blocked gadget").await;
    let (in_widget, _) = widget(g, "Blocker").await;
    let (sym_widget, _) = widget(g, "Related").await;
    assert!(link(g, target, out_widget, "fx_blocks").await);
    assert!(link(g, target, out_gadget, "fx_blocks").await);
    assert!(link(g, in_widget, target, "fx_blocks").await);
    // `relates_to` is symmetric: written from the larger id, stored ordered
    assert!(
        link(
            g,
            sym_widget.max(target),
            sym_widget.min(target),
            "relates_to"
        )
        .await
    );
    Fix {
        target,
        out_widget,
        out_gadget,
        in_widget,
        sym_widget,
    }
}

#[tokio::test]
async fn in_out_and_both() {
    let g = graph_db().await;
    let f = fixture(&g).await;
    let v = member();

    let out = list(&g, &v, f.target, &q(LinkDirection::Out))
        .await
        .unwrap();
    assert_eq!(
        set(&others(&out)),
        set(&[f.out_widget, f.out_gadget, f.sym_widget])
    );
    let inc = list(&g, &v, f.target, &q(LinkDirection::In)).await.unwrap();
    assert_eq!(set(&others(&inc)), set(&[f.in_widget, f.sym_widget]));
    let both = list(&g, &v, f.target, &q(LinkDirection::Both))
        .await
        .unwrap();
    assert_eq!(
        set(&others(&both)),
        set(&[f.out_widget, f.out_gadget, f.in_widget, f.sym_widget])
    );
    assert_eq!(both.items.len(), 4);
    assert!(both.next.is_none());

    let dir_of = |page: &LinksPage, id: Uuid| -> LinkDirection {
        page.items
            .iter()
            .find(|i| i.other.id == id)
            .unwrap()
            .direction
    };
    assert_eq!(dir_of(&both, f.out_widget), LinkDirection::Out);
    assert_eq!(dir_of(&both, f.in_widget), LinkDirection::In);
    assert_eq!(dir_of(&both, f.sym_widget), LinkDirection::Both);
}

#[tokio::test]
async fn items_carry_the_link_and_the_other_end() {
    let g = graph_db().await;
    let (target, _) = widget(&g, "Meeting").await;
    let (other, _) = widget(&g, "Follow-up").await;
    let anchor = Anchor::Time(100);
    link_with(&g, other, target, "fx_blocks", Some(anchor.clone())).await;
    let page = list(&g, &member(), target, &q(LinkDirection::In))
        .await
        .unwrap();
    let item: &LinkItem = &page.items[0];
    assert_eq!(item.kind, "fx_blocks");
    assert_eq!(item.source, "user");
    assert_eq!(item.anchor, Some(anchor));
    assert_eq!(item.direction, LinkDirection::In);
    let o = &item.other;
    assert_eq!(o.id, other);
    assert_eq!(o.canonical_ref, "WG-2".parse::<Ref>().unwrap());
    assert_eq!(o.module, "widgets");
    assert_eq!(o.entity_type, "widget");
    assert_eq!(o.title, "Follow-up");
    assert_eq!(o.chip_state, None);
    assert_eq!(o.state, EntityState::Active);
}

#[tokio::test]
async fn kind_and_prefix_filters() {
    let g = graph_db().await;
    let f = fixture(&g).await;
    let v = member();
    let by_kind = LinksQuery {
        kind: Some("relates_to".into()),
        ..q(LinkDirection::Both)
    };
    assert_eq!(
        others(&list(&g, &v, f.target, &by_kind).await.unwrap()),
        vec![f.sym_widget]
    );
    let by_prefix = LinksQuery {
        prefix: Some(Prefix::new("GD")),
        ..q(LinkDirection::Both)
    };
    assert_eq!(
        others(&list(&g, &v, f.target, &by_prefix).await.unwrap()),
        vec![f.out_gadget]
    );
    let none = LinksQuery {
        kind: Some("about".into()),
        ..q(LinkDirection::Both)
    };
    assert!(
        list(&g, &v, f.target, &none)
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
async fn a_symmetric_link_shows_from_both_endpoints() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    link(&g, a, b, "relates_to").await;
    for direction in [LinkDirection::In, LinkDirection::Out, LinkDirection::Both] {
        let from_a = list(&g, &member(), a, &q(direction)).await.unwrap();
        let from_b = list(&g, &member(), b, &q(direction)).await.unwrap();
        assert_eq!(others(&from_a), vec![b], "{direction:?}");
        assert_eq!(others(&from_b), vec![a], "{direction:?}");
        assert_eq!(from_a.items[0].direction, LinkDirection::Both);
    }
}

#[tokio::test]
async fn unreadable_endpoints_are_omitted_without_a_trace() {
    let g = graph_db().await;
    let (target, _) = widget(&g, "Target").await;
    let (visible, _) = widget(&g, "Visible").await;
    let (secret, _) = widget_with(
        &g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_widget("Secret")
        },
    )
    .await;
    let (gated, _) = widget_with(
        &g,
        NewEntity {
            acl: Acl {
                data_class: Some(DataClass::CrmPii),
                ..Acl::org()
            },
            ..new_widget("Gated")
        },
    )
    .await;
    let (granted, _) = gadget_with(
        &g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(1)], None),
            ..new_gadget("Named")
        },
    )
    .await;
    for other in [visible, secret, gated] {
        link(&g, other, target, "fx_blocks").await;
    }
    link(&g, target, granted, "fx_blocks").await;

    let page = list(&g, &member(), target, &q(LinkDirection::Both))
        .await
        .unwrap();
    assert_eq!(set(&others(&page)), set(&[visible, granted]));
    assert!(page.next.is_none());

    let with_class = viewer(Role::Member, &[DataClass::CrmPii]);
    let page = list(&g, &with_class, target, &q(LinkDirection::Both))
        .await
        .unwrap();
    assert_eq!(set(&others(&page)), set(&[visible, gated, granted]));
}

#[tokio::test]
async fn inactive_endpoints_are_omitted_unless_an_admin_asks() {
    let g = graph_db().await;
    let (target, _) = widget(&g, "Target").await;
    let (live, _) = widget(&g, "Live").await;
    let (archived, _) = widget(&g, "Archived").await;
    let (deleted, _) = widget(&g, "Deleted").await;
    for other in [live, archived, deleted] {
        link(&g, other, target, "fx_blocks").await;
    }
    {
        let mut tx = widgets_tx(&g, "alice").await;
        g.graph.archive(&mut tx, archived).await.unwrap();
        g.graph.delete(&mut tx, deleted).await.unwrap();
        tx.commit().await.unwrap();
    }
    let plain = list(&g, &admin(), target, &q(LinkDirection::In))
        .await
        .unwrap();
    assert_eq!(set(&others(&plain)), set(&[live, archived]));

    let all = LinksQuery {
        include_inactive: true,
        ..q(LinkDirection::In)
    };
    let page = list(&g, &admin(), target, &all).await.unwrap();
    assert_eq!(set(&others(&page)), set(&[live, archived, deleted]));
    let item = page.items.iter().find(|i| i.other.id == deleted).unwrap();
    assert_eq!(item.other.state, EntityState::Deleted);

    for role in [Role::Member, Role::Guest] {
        let err = list(&g, &viewer(role, &[]), target, &all)
            .await
            .unwrap_err();
        assert!(matches!(err, GraphError::Forbidden), "{role:?}");
        assert_eq!(err.error_code(), ErrorCode::Forbidden);
    }
}

#[tokio::test]
async fn the_target_must_be_readable_and_live() {
    let g = graph_db().await;
    let (hidden, _) = widget_with(
        &g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_widget("Hidden")
        },
    )
    .await;
    let (gated, _) = widget_with(
        &g,
        NewEntity {
            acl: Acl {
                data_class: Some(DataClass::CrmPii),
                ..Acl::org()
            },
            ..new_widget("Gated")
        },
    )
    .await;
    let (deleted, _) = widget(&g, "Deleted").await;
    {
        let mut tx = widgets_tx(&g, "alice").await;
        g.graph.delete(&mut tx, deleted).await.unwrap();
        tx.commit().await.unwrap();
    }
    for id in [hidden, gated, deleted, Uuid::from_u128(404)] {
        let err = list(&g, &member(), id, &q(LinkDirection::Both))
            .await
            .unwrap_err();
        assert!(matches!(err, GraphError::NotFound), "{id}");
    }
    // an admin may look into the trash, but still not past the data class
    let all = LinksQuery {
        include_inactive: true,
        ..q(LinkDirection::Both)
    };
    assert!(list(&g, &admin(), deleted, &all).await.is_ok());
    assert!(matches!(
        list(&g, &admin(), gated, &all).await.unwrap_err(),
        GraphError::NotFound
    ));
}

#[tokio::test]
async fn limit_bounds() {
    let g = graph_db().await;
    let (target, _) = widget(&g, "Target").await;
    for limit in [0, 201, u32::MAX] {
        let query = LinksQuery {
            limit,
            ..LinksQuery::default()
        };
        let err = list(&g, &member(), target, &query).await.unwrap_err();
        assert!(matches!(err, GraphError::Invalid(_)), "{limit}");
    }
    for limit in [1, 200] {
        let query = LinksQuery {
            limit,
            ..LinksQuery::default()
        };
        assert!(list(&g, &member(), target, &query).await.is_ok());
    }
    assert_eq!(LinksQuery::default().limit, 50);
}

/// 120 widgets linking to `target`, three links per `created_at` second, every sixth restricted.
async fn bulk(g: &GraphDb, target: Uuid) {
    query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
         SELECT md5('e' || g)::uuid, 'WG', 1000 + g, 'widgets', 'widget', 'Bulk ' || g, \
                CASE WHEN g % 6 = 0 THEN 'restricted' ELSE 'org' END \
         FROM generate_series(1, 120) g",
    )
    .execute(g.test.admin())
    .await
    .unwrap();
    query(
        "INSERT INTO graph.link (id, from_id, to_id, kind, source, created_by, created_via, created_at) \
         SELECT md5('l' || g)::uuid, md5('e' || g)::uuid, $1, 'fx_blocks', 'user', $2, '{}', \
                timestamptz '2026-01-01' + ((g / 3) * interval '1 second') \
         FROM generate_series(1, 120) g",
    )
    .bind(target)
    .bind(user_id("alice").as_uuid())
    .execute(g.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn pagination_returns_every_visible_link_once_in_order() {
    let g = graph_db().await;
    let (target, _) = widget(&g, "Target").await;
    bulk(&g, target).await;
    let expected: Vec<Uuid> = sqlx::query_scalar(
        "SELECT l.id FROM graph.link l JOIN graph.entity e ON e.id = l.from_id \
         WHERE l.to_id = $1 AND e.visibility = 'org' ORDER BY l.created_at DESC, l.id DESC",
    )
    .bind(target)
    .fetch_all(g.test.admin())
    .await
    .unwrap();
    assert_eq!(expected.len(), 100);

    for limit in [50u32, 30, 1] {
        if limit == 1 {
            // one page of one is enough to check the cursor shape
            let page = list(
                &g,
                &member(),
                target,
                &LinksQuery {
                    limit,
                    ..q(LinkDirection::In)
                },
            )
            .await
            .unwrap();
            assert_eq!(page.items.len(), 1);
            let last = &page.items[0];
            assert_eq!(
                page.next,
                Some(LinkCursor {
                    created_at: last.created_at,
                    id: last.link_id
                })
            );
            continue;
        }
        let mut seen = Vec::new();
        let mut after = None;
        let mut pages = 0;
        loop {
            let page = list(
                &g,
                &member(),
                target,
                &LinksQuery {
                    limit,
                    after,
                    ..q(LinkDirection::In)
                },
            )
            .await
            .unwrap();
            assert!(page.items.len() <= limit as usize);
            seen.extend(page.items.iter().map(|i| i.link_id));
            pages += 1;
            match page.next {
                Some(c) => {
                    assert_eq!(page.items.len(), limit as usize, "a full page has a cursor");
                    after = Some(c);
                }
                None => break,
            }
        }
        assert_eq!(seen, expected, "limit {limit}");
        assert_eq!(pages, 100usize.div_ceil(limit as usize));
    }
}

#[tokio::test]
async fn pagination_is_stable_when_links_are_added_between_pages() {
    let g = graph_db().await;
    let (target, _) = widget(&g, "Target").await;
    bulk(&g, target).await;
    let first = list(
        &g,
        &member(),
        target,
        &LinksQuery {
            limit: 50,
            ..q(LinkDirection::In)
        },
    )
    .await
    .unwrap();
    // a newer link arrives between the pages
    let (late, _) = widget(&g, "Late").await;
    link(&g, late, target, "fx_blocks").await;
    let second = list(
        &g,
        &member(),
        target,
        &LinksQuery {
            limit: 50,
            after: first.next,
            ..q(LinkDirection::In)
        },
    )
    .await
    .unwrap();
    let ids: Vec<Uuid> = first
        .items
        .iter()
        .chain(&second.items)
        .map(|i| i.link_id)
        .collect();
    assert_eq!(ids.len(), 100);
    assert_eq!(ids.iter().copied().collect::<HashSet<_>>().len(), 100);
    assert!(!others(&second).contains(&late));
    assert!(second.next.is_none());
    // a fresh listing starts with the new link
    let fresh = list(&g, &member(), target, &q(LinkDirection::In))
        .await
        .unwrap();
    assert_eq!(fresh.items[0].other.id, late);
}

#[tokio::test]
async fn a_page_is_one_statement() {
    let g = graph_db().await;
    let f = fixture(&g).await;
    let mut tx = widgets_tx(&g, "alice").await;
    let capture = wrapt_testkit::statements::capture();
    g.graph
        .links(&mut tx, &member(), f.target, &q(LinkDirection::Both))
        .await
        .unwrap();
    let statements = capture.finish();
    tx.rollback().await.unwrap();
    assert_eq!(statements.len(), 1, "{statements:#?}");
}

// ---- links_for_many (PF-22) ----

/// 25 widgets, each blocking `n % 4 + 1` gadgets (newest first by creation), a symmetric link
/// between neighbours, one hidden gadget (restricted to someone else) on every fifth, and one
/// restricted widget the member cannot read.
struct Many {
    targets: Vec<Uuid>,
    hidden_target: Uuid,
}

async fn many_fixture(g: &GraphDb) -> Many {
    let mut targets = Vec::new();
    for n in 0..25usize {
        let (w, _) = widget(g, &format!("Target {n}")).await;
        for k in 0..(n % 4 + 1) {
            let (gd, _) = gadget(g, &format!("Gadget {n}.{k}")).await;
            assert!(link(g, w, gd, "fx_blocks").await);
        }
        if n % 5 == 0 {
            let (hidden, _) = gadget_with(
                g,
                NewEntity {
                    acl: restricted(&[Uuid::from_u128(7)], None),
                    ..new_gadget("Hidden")
                },
            )
            .await;
            assert!(link(g, w, hidden, "fx_blocks").await);
        }
        if let Some(prev) = targets.last() {
            assert!(link(g, w.max(*prev), w.min(*prev), "relates_to").await);
        }
        targets.push(w);
    }
    let (hidden_target, _) = widget_with(
        g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_widget("Hidden target")
        },
    )
    .await;
    Many {
        targets,
        hidden_target,
    }
}

async fn many(
    g: &GraphDb,
    v: &Principal,
    targets: &[Uuid],
    query: &LinksQuery,
) -> Result<std::collections::HashMap<Uuid, Vec<LinkItem>>, GraphError> {
    let mut tx = widgets_tx(g, "alice").await;
    let out = g.graph.links_for_many(&mut tx, v, targets, query).await;
    tx.rollback().await.unwrap();
    out
}

#[tokio::test]
async fn links_for_many_equals_a_loop_of_links() {
    let g = graph_db().await;
    let fx = many_fixture(&g).await;
    let mut asked = fx.targets.clone();
    asked.push(fx.targets[3]); // a duplicate
    asked.push(fx.hidden_target);
    asked.push(Uuid::now_v7()); // unknown
    let queries = [
        q(LinkDirection::Both),
        q(LinkDirection::In),
        q(LinkDirection::Out),
        LinksQuery {
            limit: 2,
            ..q(LinkDirection::Both)
        },
        LinksQuery {
            kind: Some("relates_to".into()),
            ..q(LinkDirection::Both)
        },
        LinksQuery {
            prefix: Some(Prefix::try_new("GD").unwrap()),
            limit: 1,
            ..q(LinkDirection::Out)
        },
        LinksQuery {
            include_inactive: true,
            ..q(LinkDirection::Both)
        },
    ];
    for (viewer_name, v) in [("member", member()), ("admin", admin())] {
        for query in &queries {
            if query.include_inactive && viewer_name == "member" {
                assert!(matches!(
                    many(&g, &v, &asked, query).await,
                    Err(GraphError::Forbidden)
                ));
                continue;
            }
            let got = many(&g, &v, &asked, query).await.unwrap();
            let mut expected = std::collections::HashMap::new();
            for t in &asked {
                match list(&g, &v, *t, query).await {
                    Ok(page) => {
                        expected.insert(*t, page.items);
                    }
                    Err(GraphError::NotFound) => {}
                    Err(other) => panic!("{other:?}"),
                }
            }
            assert_eq!(got, expected, "{viewer_name} {query:?}");
        }
    }
    let got = many(&g, &member(), &asked, &q(LinkDirection::Both))
        .await
        .unwrap();
    assert_eq!(got.len(), 25, "readable targets only, once each");
    assert!(!got.contains_key(&fx.hidden_target));
    assert_eq!(
        got[&fx.targets[0]].len(),
        1 + 1,
        "one gadget, one neighbour"
    );
    assert!(got.values().any(|items| items.len() > 2));
}

#[tokio::test]
async fn links_for_many_rejects_a_cursor_and_a_bad_limit() {
    let g = graph_db().await;
    let fx = many_fixture(&g).await;
    let after = LinksQuery {
        after: Some(LinkCursor {
            created_at: "2026-01-01T00:00:00Z".parse().unwrap(),
            id: Uuid::nil(),
        }),
        ..LinksQuery::default()
    };
    assert!(matches!(
        many(&g, &member(), &fx.targets, &after).await,
        Err(GraphError::Invalid(_))
    ));
    let zero = LinksQuery {
        limit: 0,
        ..LinksQuery::default()
    };
    assert!(matches!(
        many(&g, &member(), &fx.targets, &zero).await,
        Err(GraphError::Invalid(_))
    ));
    assert!(
        many(&g, &member(), &[], &LinksQuery::default())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn links_for_many_is_one_statement_for_one_and_many_targets() {
    let g = graph_db().await;
    let fx = many_fixture(&g).await;
    for n in [1usize, 25] {
        let mut tx = widgets_tx(&g, "alice").await;
        let capture = wrapt_testkit::statements::capture();
        g.graph
            .links_for_many(
                &mut tx,
                &member(),
                &fx.targets[..n],
                &q(LinkDirection::Both),
            )
            .await
            .unwrap();
        let statements = capture.finish();
        tx.rollback().await.unwrap();
        assert_eq!(statements.len(), 1, "{n}: {statements:#?}");
    }
}
