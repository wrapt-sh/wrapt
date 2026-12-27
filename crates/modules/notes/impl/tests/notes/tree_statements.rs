//! Moving, trashing and restoring a subtree cost the same statements for 5 and for 60 pages:
//! the graph entities, the platform events, the per-descendant `notes.note.updated` events and the
//! collaboration notifications are written set-based (performance plan T3).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_notes_api::{Note, Space};
use wrapt_testkit::statements;

use crate::support::Fx;
use crate::support::pages::to_space;

const EDITOR: u128 = 2;

fn settled(statements: Vec<String>) -> Vec<String> {
    statements
        .into_iter()
        .filter(|s| !s.starts_with("SET SESSION AUTHORIZATION"))
        .collect()
}

/// A page with `pages - 1` descendants: a chain of pairs, so the tree is deep and wide.
async fn subtree(fx: &Fx, space: &Space, pages: usize) -> Note {
    let root = fx.note(EDITOR, space, "Root").await;
    let mut parent = root.clone();
    for n in 1..pages {
        let page = fx
            .child(EDITOR, space, Some(&parent), &format!("Page {n}"))
            .await;
        if n % 2 == 0 {
            parent = page;
        }
    }
    root
}

/// The statement logs of a move across spaces (with an ACL change), the trash and the restore.
async fn run(fx: &Fx, from: &Space, to: &Space, pages: usize) -> [Vec<String>; 3] {
    let root = subtree(fx, from, pages).await;
    let cx = fx.cx_of(EDITOR).await;
    let capture = statements::capture();
    fx.service
        .move_note(&cx, &root.key, to_space(to, true))
        .await
        .unwrap();
    let moved = settled(capture.finish());
    let capture = statements::capture();
    fx.service.trash(&cx, &root.key).await.unwrap();
    let trashed = settled(capture.finish());
    let capture = statements::capture();
    fx.service.restore(&cx, &root.key).await.unwrap();
    let restored = settled(capture.finish());
    [moved, trashed, restored]
}

#[tokio::test]
async fn move_trash_and_restore_cost_the_same_statements_for_five_and_sixty_pages() {
    let fx = Fx::new().await;
    let open = fx.workspace("Open").await;
    let private = fx.restricted(EDITOR, "Private").await;
    run(&fx, &open, &private, 3).await; // warm the pool and the plan caches
    let few = run(&fx, &open, &private, 5).await;
    let many = run(&fx, &open, &private, 60).await;
    for (name, (few, many)) in ["move", "trash", "restore"]
        .into_iter()
        .zip(few.iter().zip(&many))
    {
        assert_eq!(few.len(), many.len(), "{name}: statements");
        assert_eq!(
            statements::begin_count(few),
            statements::begin_count(many),
            "{name}: transactions"
        );
    }
}
