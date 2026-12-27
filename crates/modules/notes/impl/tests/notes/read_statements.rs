//! The notes tree, the attached-pages listing and the spaces list cost the same statements for
//! small and large inputs, and the spaces list is one transaction (performance plan PF-17).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_notes_api::AttachNote;
use wrapt_testkit::statements;

use crate::support::Fx;

const EDITOR: u128 = 2;

fn settled(statements: Vec<String>) -> Vec<String> {
    statements
        .into_iter()
        .filter(|s| !s.starts_with("SET SESSION AUTHORIZATION"))
        .collect()
}

#[tokio::test]
async fn tree_costs_the_same_statements_for_ten_and_a_thousand_pages() {
    let fx = Fx::new().await;
    let small = fx.workspace("Small").await;
    let large = fx.workspace("Large").await;
    let root = fx.note(EDITOR, &small, "Root").await;
    for n in 0..9 {
        fx.child(EDITOR, &small, Some(&root), &format!("Child {n}"))
            .await;
    }
    let top = fx.note(EDITOR, &large, "Root").await;
    fx.bulk_children(&large, &top, 999).await;
    let cx = fx.cx_of(EDITOR).await;
    let run = |space: &wrapt_notes_api::Space| {
        let (fx, cx, id) = (&fx, &cx, space.id);
        async move {
            let capture = statements::capture();
            let nodes = fx.service.tree(cx, id).await.unwrap();
            (nodes, settled(capture.finish()))
        }
    };
    run(&small).await; // warm the pool
    let (few, few_log) = run(&small).await;
    let (many, many_log) = run(&large).await;
    assert_eq!(few.len(), 10);
    assert_eq!(many.len(), 1000);
    assert_eq!(few_log.len(), many_log.len(), "statements");
    assert_eq!(
        statements::begin_count(&few_log),
        statements::begin_count(&many_log),
        "transactions"
    );
    // The child counts come from one grouped statement, not a count per row.
    for text in few_log.iter().chain(&many_log) {
        assert!(!text.contains("(SELECT count(*)"), "{text}");
    }
    let parent = many.iter().find(|n| n.parent.is_none()).unwrap();
    assert_eq!(parent.child_count, 999);
    assert!(
        many.iter()
            .filter(|n| n.parent.is_some())
            .all(|n| n.child_count == 0)
    );
    // Parents first, then by rank: the root precedes its children.
    assert_eq!(many[0].key, parent.key);
}

#[tokio::test]
async fn list_attached_costs_the_same_statements_for_three_and_thirty_pages() {
    let fx = Fx::new().await;
    let space = fx.workspace("Open").await;
    let cx = fx.cx_of(EDITOR).await;
    let few_thing = fx.note(EDITOR, &space, "Few").await;
    let many_thing = fx.note(EDITOR, &space, "Many").await;
    for (thing, count) in [(&few_thing, 3), (&many_thing, 30)] {
        for n in 0..count {
            let page = fx.note(EDITOR, &space, &format!("Attached {n}")).await;
            fx.service
                .attach(
                    &cx,
                    &page.key,
                    AttachNote {
                        target: thing.key.clone(),
                    },
                )
                .await
                .unwrap();
        }
    }
    let run = |key: &str| {
        let (fx, cx) = (&fx, &cx);
        let key = key.to_owned();
        async move {
            let capture = statements::capture();
            let got = fx.service.list_attached(cx, &key).await.unwrap();
            (got.len(), settled(capture.finish()))
        }
    };
    run(&few_thing.key).await;
    let (few, few_log) = run(&few_thing.key).await;
    let (many, many_log) = run(&many_thing.key).await;
    assert_eq!((few, many), (3, 30));
    assert_eq!(few_log.len(), many_log.len(), "statements");
    assert_eq!(
        statements::begin_count(&few_log),
        statements::begin_count(&many_log),
        "transactions"
    );
}

#[tokio::test]
async fn list_spaces_is_one_transaction_with_and_without_a_private_space() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(EDITOR).await;
    for round in ["first (creates the private space)", "second"] {
        let capture = statements::capture();
        let spaces = fx.service.list_spaces(&cx).await.unwrap();
        let log = settled(capture.finish());
        assert!(!spaces.is_empty(), "{round}");
        assert_eq!(statements::begin_count(&log), 1, "{round}: {log:#?}");
    }
}
