//! Order and move under the tree lock (plan D4): siblings, anchors, cycles, concurrent hierarchy
//! writes, cross-space moves with the Share decision and the visibility confirmation, and the
//! collaboration notifications.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use serde_json::{Value, json};
use sqlx::postgres::PgListener;
use uuid::Uuid;
use wrapt_events::{AclSnapshot, Visibility};
use wrapt_notes_api::{MoveNote, NotesError, SpaceRole};

use crate::support::pages::{create, to_space, under};
use crate::support::{ADMIN, Fx};

const EDITOR: u128 = 2;
const VIEWER: u128 = 3;
const OUTSIDER: u128 = 4;

fn pointers(error: NotesError) -> Vec<String> {
    match error {
        NotesError::Invalid(errors) => errors.into_iter().map(|e| e.pointer).collect(),
        other => panic!("expected a validation error, got {other:?}"),
    }
}

async fn titles(fx: &Fx, space: &wrapt_notes_api::Space) -> Vec<String> {
    fx.outline(EDITOR, space)
        .await
        .into_iter()
        .map(|n| n.1)
        .collect()
}

#[tokio::test]
async fn pages_reorder_with_anchors_taken_from_the_current_neighbour() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let a = fx.note(EDITOR, &space, "A").await;
    let b = fx.note(EDITOR, &space, "B").await;
    let c = fx.note(EDITOR, &space, "C").await;
    let d = fx.note(EDITOR, &space, "D").await;
    assert_eq!(titles(&fx, &space).await, ["A", "B", "C", "D"]);

    fx.move_to(
        EDITOR,
        &d,
        MoveNote {
            after: Some(a.key.clone()),
            ..MoveNote::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(titles(&fx, &space).await, ["A", "D", "B", "C"]);
    fx.move_to(
        EDITOR,
        &c,
        MoveNote {
            before: Some(a.key.clone()),
            ..MoveNote::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(titles(&fx, &space).await, ["C", "A", "D", "B"]);
    // Many moves to the same spot keep the order total (ranks stay distinct).
    for _ in 0..12 {
        fx.move_to(
            EDITOR,
            &b,
            MoveNote {
                after: Some(c.key.clone()),
                ..MoveNote::default()
            },
        )
        .await
        .unwrap();
        fx.move_to(
            EDITOR,
            &d,
            MoveNote {
                after: Some(c.key.clone()),
                ..MoveNote::default()
            },
        )
        .await
        .unwrap();
    }
    assert_eq!(titles(&fx, &space).await, ["C", "D", "B", "A"]);
    // Without an anchor, a move to another parent goes last; a no-op move changes nothing.
    let parent = fx.note(EDITOR, &space, "Parent").await;
    let existing = fx.child(EDITOR, &space, Some(&parent), "Existing").await;
    let moved = fx.move_to(EDITOR, &a, under(&parent)).await.unwrap();
    assert_eq!(moved.parent.as_deref(), Some(parent.key.as_str()));
    let outline = fx.outline(EDITOR, &space).await;
    let kids: Vec<&str> = outline
        .iter()
        .filter(|n| n.2.as_deref() == Some(parent.key.as_str()))
        .map(|n| n.1.as_str())
        .collect();
    assert_eq!(kids, ["Existing", "A"]);
    let again = fx.move_to(EDITOR, &a, under(&parent)).await.unwrap();
    assert_eq!(again.version, moved.version);
    let _ = existing;
}

#[tokio::test]
async fn anchors_must_be_siblings_the_caller_can_read() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let a = fx.note(EDITOR, &space, "A").await;
    let b = fx.note(EDITOR, &space, "B").await;
    let child = fx.child(EDITOR, &space, Some(&a), "Child").await;
    // A page of another parent group is not an anchor for a move within this group.
    let wrong_group = fx
        .move_to(
            EDITOR,
            &b,
            MoveNote {
                after: Some(child.key.clone()),
                ..MoveNote::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(wrong_group), ["/after"]);
    // Nor is an unknown or malformed key.
    for key in ["N-99999", "garbage"] {
        let error = fx
            .move_to(
                EDITOR,
                &b,
                MoveNote {
                    before: Some(key.to_owned()),
                    ..MoveNote::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(pointers(error), ["/before"], "{key}");
    }
    // An anchor in the target parent group works.
    fx.move_to(
        EDITOR,
        &b,
        MoveNote {
            parent: Some(Some(a.key.clone())),
            after: Some(child.key.clone()),
            ..MoveNote::default()
        },
    )
    .await
    .unwrap();
    // Itself is not an anchor.
    let error = fx
        .move_to(
            EDITOR,
            &b,
            MoveNote {
                after: Some(b.key.clone()),
                ..MoveNote::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(error), ["/after"]);
    let both = fx
        .move_to(
            EDITOR,
            &b,
            MoveNote {
                after: Some(a.key.clone()),
                before: Some(a.key.clone()),
                ..MoveNote::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(both), ["/before"]);
}

#[tokio::test]
async fn a_page_cannot_move_under_itself_or_a_descendant() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let a = fx.note(EDITOR, &space, "A").await;
    let b = fx.child(EDITOR, &space, Some(&a), "B").await;
    let c = fx.child(EDITOR, &space, Some(&b), "C").await;
    for (page, target) in [(&a, &a), (&a, &b), (&a, &c), (&b, &c)] {
        let error = fx.move_to(EDITOR, page, under(target)).await.unwrap_err();
        assert_eq!(
            pointers(error),
            ["/parent"],
            "{} under {}",
            page.key,
            target.key
        );
    }
    // Up and out is fine.
    let top = fx
        .move_to(
            EDITOR,
            &c,
            MoveNote {
                parent: Some(None),
                ..MoveNote::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(top.parent, None);
    let moved = fx.move_to(EDITOR, &a, under(&c)).await.unwrap();
    assert_eq!(moved.breadcrumbs.len(), 1);
}

#[tokio::test]
async fn opposite_concurrent_moves_leave_no_cycle() {
    for round in 0..6 {
        let fx = Fx::new().await;
        let space = fx.workspace("Product").await;
        let a = fx.note(EDITOR, &space, "A").await;
        let b = fx.note(EDITOR, &space, "B").await;
        // Different parents for the second round shape.
        let (a, b) = if round % 2 == 0 {
            (a, b)
        } else {
            let p = fx.note(EDITOR, &space, "P").await;
            let q = fx.note(EDITOR, &space, "Q").await;
            let a = fx.child(EDITOR, &space, Some(&p), "A2").await;
            let b = fx.child(EDITOR, &space, Some(&q), "B2").await;
            (a, b)
        };
        let (cx_a, cx_b) = (fx.cx_of(EDITOR).await, fx.cx_of(ADMIN).await);
        let (first, second) = tokio::join!(
            fx.service.move_note(&cx_a, &a.key, under(&b)),
            fx.service.move_note(&cx_b, &b.key, under(&a)),
        );
        let ok = [first.is_ok(), second.is_ok()];
        assert_eq!(ok.iter().filter(|o| **o).count(), 1, "{first:?} {second:?}");
        for result in [first, second] {
            if let Err(error) = result {
                assert_eq!(pointers(error), ["/parent"]);
            }
        }
        // No page is its own ancestor.
        let cyclic: i64 = sqlx::query_scalar(
            "WITH RECURSIVE up AS (
                SELECT id, parent_id, id AS start, 1 AS depth FROM notes.note
                UNION ALL
                SELECT n.id, n.parent_id, up.start, up.depth + 1
                  FROM notes.note n JOIN up ON n.id = up.parent_id WHERE up.depth < 20)
             SELECT count(*) FROM up WHERE id = start AND depth > 1",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(cyclic, 0);
    }
}

/// Every live page is in its parent's space and no live page has a trashed parent.
async fn assert_tree_consistent(fx: &Fx) {
    let broken: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM notes.note c JOIN notes.note p ON p.id = c.parent_id
         WHERE c.space_id <> p.space_id OR (c.deleted_at IS NULL AND p.deleted_at IS NOT NULL)",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(broken, 0, "a child was left behind");
}

#[tokio::test]
async fn a_child_created_during_a_cross_space_move_moves_with_its_parent_or_is_refused() {
    for _ in 0..8 {
        let fx = Fx::new().await;
        let from = fx.workspace("From").await;
        let to = fx.workspace("To").await;
        let parent = fx.note(EDITOR, &from, "Parent").await;
        fx.child(EDITOR, &from, Some(&parent), "Existing").await;
        let (cx_a, cx_b) = (fx.cx_of(EDITOR).await, fx.cx_of(ADMIN).await);
        let (created, moved) = tokio::join!(
            fx.service
                .create(&cx_a, create(&from, Some(&parent), "Concurrent child")),
            fx.service
                .move_note(&cx_b, &parent.key, to_space(&to, true)),
        );
        moved.unwrap();
        match created {
            Ok(child) => {
                let after = fx.service.get(&cx_a, &child.key).await.unwrap();
                assert_eq!(after.space.id, to.id, "left behind in the old space");
            }
            Err(error) => assert_eq!(pointers(error), ["/parent"]),
        }
        assert_tree_consistent(&fx).await;
    }
}

#[tokio::test]
async fn a_child_created_during_a_trash_is_trashed_with_its_parent_or_refused() {
    for _ in 0..8 {
        let fx = Fx::new().await;
        let space = fx.workspace("Product").await;
        let parent = fx.note(EDITOR, &space, "Parent").await;
        let (cx_a, cx_b) = (fx.cx_of(EDITOR).await, fx.cx_of(ADMIN).await);
        let (created, trashed) = tokio::join!(
            fx.service
                .create(&cx_a, create(&space, Some(&parent), "Concurrent child")),
            fx.service.trash(&cx_b, &parent.key),
        );
        trashed.unwrap();
        match created {
            Ok(child) => {
                // Trashed with the parent: no longer readable.
                assert_eq!(
                    fx.service.get(&cx_a, &child.key).await.unwrap_err(),
                    NotesError::NotFound
                );
            }
            Err(error) => assert_eq!(pointers(error), ["/parent"]),
        }
        assert_tree_consistent(&fx).await;
    }
}

#[tokio::test]
async fn moves_and_creates_in_one_group_do_not_deadlock_in_either_order() {
    let fx = Fx::new().await;
    let one = fx.workspace("One").await;
    let two = fx.workspace("Two").await;
    let a = fx.note(EDITOR, &one, "A").await;
    let b = fx.note(EDITOR, &two, "B").await;
    let cx = fx.cx_of(EDITOR).await;
    let work = async {
        let mut tasks = Vec::new();
        for n in 0..6 {
            let (service, cx) = (fx.service.clone(), cx.clone());
            let (a, b, one, two) = (a.clone(), b.clone(), one.clone(), two.clone());
            tasks.push(tokio::spawn(async move {
                // Opposite space orders: A to Two while B to One, plus creates in both.
                let moves = if n % 2 == 0 {
                    service.move_note(&cx, &a.key, to_space(&two, true)).await
                } else {
                    service.move_note(&cx, &b.key, to_space(&one, true)).await
                };
                let created = service
                    .create(&cx, create(&one, None, &format!("New {n}")))
                    .await;
                (moves.map(|_| ()), created.map(|_| ()))
            }));
        }
        for task in tasks {
            let (moves, created) = task.await.unwrap();
            assert!(
                moves.is_ok() || matches!(moves, Err(NotesError::NotFound)),
                "{moves:?}"
            );
            assert!(created.is_ok(), "{created:?}");
        }
    };
    tokio::time::timeout(Duration::from_secs(60), work)
        .await
        .expect("a deadlock");
    assert_tree_consistent(&fx).await;
}

// ---- cross-space moves ----

async fn acl_of(fx: &Fx, id: Uuid) -> (String, Vec<Uuid>) {
    sqlx::query_as("SELECT visibility, acl_principals FROM notes.note WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn graph_acl(fx: &Fx, id: Uuid) -> (String, Vec<Uuid>) {
    sqlx::query_as("SELECT visibility, acl_principals FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_cross_space_move_needs_confirmation_when_visibility_changes() {
    let fx = Fx::new().await;
    let open = fx.workspace("Open").await;
    let team = fx.restricted(EDITOR, "Team").await;
    let root = fx.note(EDITOR, &open, "Root").await;
    let child = fx.child(EDITOR, &open, Some(&root), "Child").await;
    let grandchild = fx.child(EDITOR, &open, Some(&child), "Grandchild").await;
    let before = fx.row(&root).await;

    let refused = fx
        .move_to(EDITOR, &root, to_space(&team, false))
        .await
        .unwrap_err();
    let NotesError::Conflict(message) = refused else {
        panic!("expected a conflict");
    };
    assert!(
        message.contains("workspace") && message.contains("restricted"),
        "{message}"
    );
    assert!(!message.contains("Root"), "no content in the message");
    assert_eq!(fx.row(&root).await, before, "nothing changed");

    let moved = fx
        .move_to(EDITOR, &root, to_space(&team, true))
        .await
        .unwrap();
    assert_eq!(moved.space.id, team.id);
    assert_eq!(moved.parent, None);
    for page in [&root, &child, &grandchild] {
        let id = page.id.as_uuid();
        assert_eq!(
            acl_of(&fx, id).await,
            ("restricted".to_owned(), vec![team.id.as_uuid()])
        );
        assert_eq!(graph_acl(&fx, id).await, acl_of(&fx, id).await);
        let space: Uuid = sqlx::query_scalar("SELECT space_id FROM notes.note WHERE id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(space, team.id.as_uuid());
    }
    // The subtree kept its shape.
    let outline = fx.outline(EDITOR, &team).await;
    assert_eq!(
        outline,
        [
            (root.key.clone(), "Root".to_owned(), None),
            (
                child.key.clone(),
                "Child".to_owned(),
                Some(root.key.clone())
            ),
            (
                grandchild.key.clone(),
                "Grandchild".to_owned(),
                Some(child.key.clone())
            ),
        ]
    );
    assert!(fx.outline(EDITOR, &open).await.is_empty());
    // Someone outside the team can no longer read any of it.
    let outsider = fx.cx_of(OUTSIDER).await;
    assert_eq!(
        fx.service
            .get(&outsider, &grandchild.key)
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
}

#[tokio::test]
async fn moving_between_workspace_spaces_needs_no_confirmation_and_keeps_the_acl() {
    let fx = Fx::new().await;
    let one = fx.workspace("One").await;
    let two = fx.workspace("Two").await;
    let root = fx.note(EDITOR, &one, "Root").await;
    let moved = fx
        .move_to(EDITOR, &root, to_space(&two, false))
        .await
        .unwrap();
    assert_eq!(moved.space.id, two.id);
    assert_eq!(
        acl_of(&fx, root.id.as_uuid()).await,
        ("org".to_owned(), vec![])
    );
    let events = fx.events_of("notes.note.moved").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["acl"]["visibility"], "org");
}

#[tokio::test]
async fn the_moved_event_is_hidden_from_a_reader_of_only_one_side() {
    let fx = Fx::new().await;
    let left = fx.restricted(EDITOR, "Left").await;
    let right = fx.restricted(EDITOR, "Right").await;
    let page = fx.note(EDITOR, &left, "Page").await;
    fx.move_to(EDITOR, &page, to_space(&right, true))
        .await
        .unwrap();
    let events = fx.events_of("notes.note.moved").await;
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event["subject_ref"], page.key);
    assert_eq!(event["acl"]["visibility"], "restricted");
    let principals: Vec<Uuid> = serde_json::from_value(event["acl"]["principals"].clone()).unwrap();
    assert!(!principals.contains(&left.id.as_uuid()), "{principals:?}");
    assert!(!principals.contains(&right.id.as_uuid()), "{principals:?}");
    let expected = AclSnapshot::conjunction(
        &AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
            data_classes: Vec::new(),
            visibility: Visibility::Restricted,
            principals: vec![left.id.as_uuid()],
            data_class: None,
        },
        &AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
            data_classes: Vec::new(),
            visibility: Visibility::Restricted,
            principals: vec![right.id.as_uuid()],
            data_class: None,
        },
    );
    assert_eq!(
        event["acl"]["principals"],
        json!(expected.principals),
        "the conjunction of both sides"
    );
    let payload = &event["payload"];
    assert_eq!(payload["from_space"], json!(left.id.as_uuid()));
    assert_eq!(payload["to_space"], json!(right.id.as_uuid()));
    assert_eq!(payload["pages_moved"], 1);
    assert_eq!(event["facets"]["space_kind"], "restricted");
}

#[tokio::test]
async fn a_cross_space_move_needs_editor_in_both_spaces_and_a_visible_target() {
    let fx = Fx::new().await;
    let open = fx.workspace("Open").await;
    let team = fx.restricted(ADMIN, "Team").await;
    fx.member(&team, ADMIN, EDITOR, SpaceRole::Viewer).await;
    fx.member(&team, ADMIN, VIEWER, SpaceRole::Editor).await;
    let page = fx.note(EDITOR, &open, "Page").await;
    // Viewer in the target: refused.
    assert_eq!(
        fx.move_to(EDITOR, &page, to_space(&team, true))
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    // Not a member of the target: the space does not exist for them.
    assert_eq!(
        fx.move_to(OUTSIDER, &page, to_space(&team, true))
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    // A viewer of the source cannot move at all.
    let cx = fx.cx_of(ADMIN).await;
    fx.service
        .update_space(
            &cx,
            open.id,
            wrapt_notes_api::SpacePatch {
                default_role: Some(SpaceRole::Viewer),
                ..wrapt_notes_api::SpacePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        fx.move_to(VIEWER, &page, to_space(&open, true))
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    // Unknown target space.
    let ghost = wrapt_notes_api::SpaceId::from_uuid(Uuid::now_v7());
    let error = fx
        .move_to(
            ADMIN,
            &page,
            MoveNote {
                space_id: Some(ghost),
                ..MoveNote::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error, NotesError::NotFound);
}

#[tokio::test]
async fn a_move_notifies_the_collaboration_leader_for_every_moved_page() {
    let fx = Fx::new().await;
    let one = fx.workspace("One").await;
    let two = fx.workspace("Two").await;
    let root = fx.note(EDITOR, &one, "Root").await;
    let child = fx.child(EDITOR, &one, Some(&root), "Child").await;
    let mut listener = PgListener::connect_with(fx.test.admin()).await.unwrap();
    listener.listen("notes_access").await.unwrap();
    fx.move_to(EDITOR, &root, to_space(&two, true))
        .await
        .unwrap();
    let mut seen = Vec::new();
    for _ in 0..2 {
        let note = tokio::time::timeout(Duration::from_secs(5), listener.recv())
            .await
            .expect("a notification")
            .unwrap();
        seen.push(note.payload().to_owned());
    }
    seen.sort();
    let mut want = vec![
        format!("note:{}", root.id.as_uuid()),
        format!("note:{}", child.id.as_uuid()),
    ];
    want.sort();
    assert_eq!(seen, want);
}

#[tokio::test]
async fn a_subtree_of_more_than_a_thousand_pages_does_not_move() {
    let fx = Fx::new().await;
    let one = fx.workspace("One").await;
    let two = fx.workspace("Two").await;
    let root = fx.note(EDITOR, &one, "Root").await;
    fx.bulk_children(&one, &root, 1000).await; // 1,001 with the root
    let error = fx
        .move_to(EDITOR, &root, to_space(&two, true))
        .await
        .unwrap_err();
    assert!(matches!(error, NotesError::Invalid(_)), "{error:?}");
    // Exactly 1,000 pages is fine.
    sqlx::query("DELETE FROM notes.note WHERE number = 1000001")
        .execute(fx.test.admin())
        .await
        .unwrap();
    // (The bulk rows have no graph entities, so only the size check is exercised here.)
    let again = fx.move_to(EDITOR, &root, to_space(&two, true)).await;
    assert!(
        !matches!(again, Err(NotesError::Invalid(_))),
        "the size limit is inclusive: {again:?}"
    );
}

#[tokio::test]
async fn the_moved_page_and_the_idempotent_reorder_report_versions() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let a = fx.note(EDITOR, &space, "A").await;
    let b = fx.note(EDITOR, &space, "B").await;
    let moved = fx
        .move_to(
            EDITOR,
            &a,
            MoveNote {
                after: Some(b.key.clone()),
                ..MoveNote::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(moved.version, a.version.next().unwrap());
    let events = fx.events_of("notes.note.moved").await;
    assert_eq!(events[0]["subject_version"], moved.version.get());
    assert_eq!(
        events[0]["payload"]["from_parent"],
        Value::Null,
        "{:?}",
        events[0]["payload"]
    );
}
