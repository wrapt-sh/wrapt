//! What a plugin with a database login of its own reads of the graph: the same as the server, with
//! the titles of other modules' records from Wrapt. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use uuid::Uuid;
use wrapt_core::principal::{DataClass, Principal, Role};
use wrapt_core::refs::Ref;
use wrapt_db::{Db, Tx};
use wrapt_graph::{
    Access, AskWrapt, EntityState, Graph, GraphError, GraphRegistry, LinkDirection, LinkSource,
    LinksQuery, NewLink, RecordsError, Resolution, ResolveState,
};

use crate::plugin_login::{plugin, run};
use crate::support::write::{
    external, gadget, gadget_with, new_gadget, new_widget, restricted, set_state, widget,
    widget_with,
};
use crate::support::{
    GADGETS, GD, GraphDb, fixture_registry, principal, user_ctx, user_id, widgets_tx,
};

/// The registry in the program of the gadgets: nothing of the widgets.
fn own_registry() -> GraphRegistry {
    let all = fixture_registry();
    let gadgets = all.modules().iter().find(|m| m.module == "gadgets");
    GraphRegistry::builder()
        .module(gadgets.unwrap().clone())
        .build()
        .unwrap()
}

/// Wrapt, which answers with what `caller` may see.
fn wrapt(g: &GraphDb, caller: &Principal) -> AskWrapt {
    let (db, graph, caller) = (g.test.db().clone(), g.graph.clone(), caller.clone());
    Arc::new(move |_, refs| {
        let (db, graph, caller) = (db.clone(), graph.clone(), caller.clone());
        Box::pin(async move {
            let mut tx = Tx::begin(&db, wrapt_graph::SCHEMA, &user_ctx("alice"))
                .await
                .unwrap();
            let found = graph.resolve(&mut tx, &caller, &refs).await.unwrap();
            Ok(found.into_iter().map(Some).collect())
        })
    })
}

fn answers(
    answer: impl Fn(&Ref) -> Result<Option<Resolution>, RecordsError> + Send + Sync + 'static,
) -> AskWrapt {
    Arc::new(move |_, refs| {
        let all = refs.iter().map(&answer).collect();
        Box::pin(async move { all })
    })
}

fn member(name: &str, classes: &[DataClass]) -> Principal {
    principal(Role::Member, &[user_id(name).as_uuid()], classes)
}

struct Records {
    /// Two gadgets, which belong to the plugin.
    own: [Uuid; 2],
    refs: Vec<Ref>,
}

/// Two gadgets with links to and from records of every kind and state.
async fn records(g: &GraphDb) -> Records {
    let only_bob = restricted(&[user_id("bob").as_uuid()], None);
    let (first, _) = gadget(g, "First").await;
    let mut second = new_gadget("Second");
    second.acl = restricted(&[user_id("alice").as_uuid()], None);
    let (second, _) = gadget_with(g, second).await;
    let account = external(g, "acme").await;
    let (open, _) = widget(g, "Open").await;
    let mut hidden = new_widget("Hidden");
    hidden.acl = only_bob.clone();
    let (hidden, _) = widget_with(g, hidden).await;
    let mut classed = new_widget("Revenue");
    classed.acl.data_class = Some(DataClass::Revenue);
    let (classed, _) = widget_with(g, classed).await;
    let (archived, _) = widget(g, "Archived").await;
    let (deleted, _) = widget(g, "Deleted").await;
    let (loser, _) = widget(g, "Loser").await;
    let part = run(g, "Digest", wrapt_graph::Acl::org()).await;

    let mut tx = widgets_tx(g, "alice").await;
    for other in [
        open, hidden, classed, archived, deleted, loser, part, account, second,
    ] {
        let kinds: &[(&str, bool)] = if other == account || other == second || other == part {
            &[("created_from", true), ("relates_to", true)]
        } else {
            &[("fx_blocks", false), ("relates_to", true)]
        };
        for (kind, outgoing) in kinds {
            let (from, to) = if *outgoing {
                (first, other)
            } else {
                (other, first)
            };
            let link = NewLink {
                from,
                to,
                kind: (*kind).to_owned(),
                source: LinkSource::User,
                anchor: None,
            };
            g.graph.link(&mut tx, Access::System, link).await.unwrap();
        }
    }
    tx.commit().await.unwrap();
    set_state(g, archived, "archived", None).await;
    set_state(g, deleted, "deleted", None).await;
    set_state(g, loser, "merged", Some(open)).await;
    let keys = [
        "GD-1",
        "GD-2",
        "GD-9",
        "WG-1",
        "WG-2",
        "WG-3",
        "WG-4",
        "WG-5",
        "WG-6",
        "WG-7/part-1",
        "WG-99",
        "gx:acme",
        "gx:nobody",
        "XX-1",
    ];
    Records {
        own: [first, second],
        refs: keys.iter().map(|k| k.parse().unwrap()).collect(),
    }
}

async fn plugin_tx(db: &Db) -> Tx {
    Tx::begin(db, GADGETS, &user_ctx("alice")).await.unwrap()
}

#[tokio::test]
async fn a_plugin_reads_what_the_server_reads() {
    let (g, db) = plugin().await;
    let all = records(&g).await;
    let mut seen = 0;
    for viewer in [
        member("alice", &[]),
        member("alice", &[DataClass::Revenue]),
        member("bob", &[]),
        principal(Role::Admin, &[user_id("carol").as_uuid()], &[]),
    ] {
        let mine = Graph::of_plugin(own_registry(), wrapt(&g, &viewer));
        let mut server = widgets_tx(&g, "alice").await;
        let mut own = plugin_tx(&db).await;
        let expected = g.graph.resolve(&mut server, &viewer, &all.refs).await;
        let found = mine.resolve(&mut own, &viewer, &all.refs).await;
        assert_eq!(found.unwrap(), expected.unwrap());

        for direction in [LinkDirection::In, LinkDirection::Out, LinkDirection::Both] {
            for (kind, prefix, limit) in [
                (None, None, 50),
                (None, None, 3),
                (Some("fx_blocks"), None, 50),
                (None, Some(GD), 50),
            ] {
                let q = LinksQuery {
                    direction,
                    kind: kind.map(str::to_owned),
                    prefix,
                    limit,
                    ..LinksQuery::default()
                };
                for target in all.own {
                    let expected = g.graph.links(&mut server, &viewer, target, &q).await;
                    let found = mine.links(&mut own, &viewer, target, &q).await;
                    match (found, expected) {
                        (Ok(found), Ok(expected)) => {
                            seen += found.items.len();
                            assert_eq!(found, expected, "{q:?}");
                        }
                        (Err(GraphError::NotFound), Err(GraphError::NotFound)) => {}
                        other => panic!("{other:?}"),
                    }
                }
                let expected = g.graph.links_for_many(&mut server, &viewer, &all.own, &q);
                let found = mine.links_for_many(&mut own, &viewer, &all.own, &q);
                assert_eq!(found.await.unwrap(), expected.await.unwrap(), "{q:?}");
            }
        }
    }
    assert!(seen > 50, "{seen}");
}

#[tokio::test]
async fn the_smaller_of_the_two_answers_counts() {
    let (g, db) = plugin().await;
    let all = records(&g).await;
    let viewer = member("alice", &[]);
    let of = |found: &[Resolution], key: &str| {
        let key: Ref = key.parse().unwrap();
        found.iter().find(|r| r.reference == key).unwrap().clone()
    };
    let mut own = plugin_tx(&db).await;

    // Wrapt answers for somebody who sees more: the viewer still sees only the own part.
    let more = member("bob", &[DataClass::Revenue]);
    let graph = Graph::of_plugin(own_registry(), wrapt(&g, &more));
    let found = graph.resolve(&mut own, &viewer, &all.refs).await.unwrap();
    assert_eq!(of(&found, "WG-2").state, ResolveState::Unavailable);
    let classed = of(&found, "WG-3");
    assert_eq!(classed.state, ResolveState::Restricted);
    assert_eq!((classed.id, classed.title), (None, None));
    let q = LinksQuery::default();
    let links = graph.links(&mut own, &viewer, all.own[0], &q).await;
    let titles: Vec<String> = links
        .unwrap()
        .items
        .into_iter()
        .map(|i| i.other.title)
        .collect();
    assert!(!titles.iter().any(|t| t == "Hidden" || t == "Revenue"));
    assert!(titles.iter().any(|t| t == "Open"));

    // Wrapt shows nothing of the others, such as when their plugin is off.
    let nothing = answers(|r| {
        Ok(Some(Resolution {
            reference: r.clone(),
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
        }))
    });
    let graph = Graph::of_plugin(own_registry(), nothing);
    let found = graph.resolve(&mut own, &viewer, &all.refs).await.unwrap();
    for key in ["WG-1", "WG-3", "WG-4", "WG-5", "WG-6", "WG-7/part-1"] {
        assert_eq!(of(&found, key).state, ResolveState::Unavailable, "{key}");
    }
    assert_eq!(of(&found, "GD-2").title.as_deref(), Some("Second"));
    let links = graph.links(&mut own, &viewer, all.own[0], &q).await;
    let items = links.unwrap().items;
    assert!(!items.is_empty());
    for item in items {
        assert!(["gadget", "gadget_account"].contains(&item.other.entity_type.as_str()));
        assert_eq!(item.other.state, EntityState::Active);
    }
}

#[tokio::test]
async fn a_hidden_record_looks_like_none() {
    let (g, db) = plugin().await;
    let all = records(&g).await;
    let viewer = member("alice", &[]);
    let graph = Graph::of_plugin(own_registry(), wrapt(&g, &viewer));
    let mut own = plugin_tx(&db).await;
    let [hidden, none]: [Ref; 2] = ["WG-2", "WG-99"].map(|k| k.parse().unwrap());
    let refs = [hidden.clone(), none];
    let found = graph.resolve(&mut own, &viewer, &refs).await.unwrap();
    let as_hidden = Resolution {
        reference: hidden,
        ..found[1].clone()
    };
    assert_eq!(found[0], as_hidden);

    // The same number of links, and the same page, as if the hidden ones were not there.
    let q = LinksQuery {
        limit: 200,
        ..LinksQuery::default()
    };
    let before = graph
        .links(&mut own, &viewer, all.own[0], &q)
        .await
        .unwrap();
    drop(own);
    sqlx::query(
        "DELETE FROM graph.link l USING graph.entity e \
         WHERE e.id IN (l.from_id, l.to_id) AND e.title = 'Hidden'",
    )
    .execute(g.test.admin())
    .await
    .unwrap();
    let mut own = plugin_tx(&db).await;
    let after = graph.links(&mut own, &viewer, all.own[0], &q).await;
    assert_eq!(after.unwrap(), before);

    // A target the viewer may not see fails like one that is not there.
    let bob = member("bob", &[]);
    for target in [all.own[1], Uuid::now_v7()] {
        let links = graph.links(&mut own, &bob, target, &q).await;
        assert!(matches!(links, Err(GraphError::NotFound)), "{links:?}");
    }
}

#[tokio::test]
async fn one_question_for_a_whole_list() {
    let (g, db) = plugin().await;
    let all = records(&g).await;
    let viewer = member("alice", &[]);
    let asked = Arc::new(AtomicUsize::new(0));
    let (count, ask) = (asked.clone(), wrapt(&g, &viewer));
    let counting: AskWrapt = Arc::new(move |viewer, refs| {
        count.fetch_add(1, Ordering::Relaxed);
        ask(viewer, refs)
    });
    let graph = Graph::of_plugin(own_registry(), counting);
    let mut own = plugin_tx(&db).await;
    let q = LinksQuery::default();
    let page = graph
        .links(&mut own, &viewer, all.own[0], &q)
        .await
        .unwrap();
    assert!(page.items.len() > 5);
    assert_eq!(asked.swap(0, Ordering::Relaxed), 1);
    let lists = graph.links_for_many(&mut own, &viewer, &all.own, &q);
    assert_eq!(lists.await.unwrap().len(), 2);
    assert_eq!(asked.swap(0, Ordering::Relaxed), 1);
    graph.resolve(&mut own, &viewer, &all.refs).await.unwrap();
    assert_eq!(asked.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn without_wrapt_the_others_have_no_title() {
    let (g, db) = plugin().await;
    let all = records(&g).await;
    let viewer = member("alice", &[]);
    let mut own = plugin_tx(&db).await;
    // No answer, and an answer that is not about the viewer.
    for no_answer in [
        answers(|_| Err(RecordsError::Unavailable)),
        answers(|_| Ok(None)),
    ] {
        let graph = Graph::of_plugin(own_registry(), no_answer);
        let open = "WG-1".parse().unwrap();
        let found = graph.resolve_one(&mut own, &viewer, &open).await.unwrap();
        assert_eq!(
            (found.state, found.title, found.url),
            (ResolveState::Active, None, None)
        );
        let q = LinksQuery::default();
        let page = graph
            .links(&mut own, &viewer, all.own[0], &q)
            .await
            .unwrap();
        let title = |kind: &str| {
            let of_kind = page.items.iter().find(|i| i.other.entity_type == kind);
            of_kind.unwrap().other.title.clone()
        };
        assert_eq!(
            (title("widget"), title("gadget")),
            (String::new(), "Second".to_owned())
        );
    }

    let away = Graph::of_plugin(own_registry(), answers(|_| panic!("asked")));
    // Nobody is asked about the own ones, also before they are saved.
    let new = new_gadget("Third");
    away.register_entity(&mut own, new).await.unwrap();
    let refs = ["GD-1", "GD-3", "gx:acme"].map(|k| k.parse().unwrap());
    let found = away.resolve(&mut own, &viewer, &refs).await.unwrap();
    let titles: Vec<_> = found.iter().map(|r| r.title.as_deref()).collect();
    assert_eq!(
        titles,
        [Some("First"), Some("Third"), Some("Example account")]
    );
}
