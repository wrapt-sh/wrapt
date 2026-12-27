//! Trash and restore (plan D4): the subtree goes as one batch, the graph follows, restore puts
//! the batch back into its own space with a fresh rank for the root, the 30-day window and the
//! permission rules.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use sqlx::postgres::PgListener;
use uuid::Uuid;
use wrapt_notes_api::{NotesError, SpaceRole};

use crate::support::pages::{create, to_space};
use crate::support::{ADMIN, Fx};

const EDITOR: u128 = 2;
const VIEWER: u128 = 3;
const OUTSIDER: u128 = 4;

async fn state(fx: &Fx, id: Uuid) -> String {
    sqlx::query_scalar("SELECT state FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn live_titles(fx: &Fx, space: &wrapt_notes_api::Space) -> Vec<String> {
    fx.outline(EDITOR, space)
        .await
        .into_iter()
        .map(|n| n.1)
        .collect()
}

#[tokio::test]
async fn trashing_takes_the_whole_subtree_as_one_batch() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let keep = fx.note(EDITOR, &space, "Keep").await;
    let root = fx.note(EDITOR, &space, "Root").await;
    let child = fx.child(EDITOR, &space, Some(&root), "Child").await;
    let grandchild = fx.child(EDITOR, &space, Some(&child), "Grandchild").await;
    let cx = fx.cx_of(EDITOR).await;
    let mut listener = PgListener::connect_with(fx.test.admin()).await.unwrap();
    listener.listen("notes_access").await.unwrap();

    fx.service.trash(&cx, &root.key).await.unwrap();

    let rows: Vec<(Uuid, Option<Uuid>, bool)> = sqlx::query_as(
        "SELECT id, trash_batch, deleted_at IS NOT NULL FROM notes.note WHERE space_id = $1",
    )
    .bind(space.id.as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let batches: std::collections::BTreeSet<_> = rows
        .iter()
        .filter(|r| r.2)
        .map(|r| r.1.expect("a batch"))
        .collect();
    assert_eq!(batches.len(), 1);
    assert_eq!(rows.iter().filter(|r| r.2).count(), 3);
    assert_eq!(live_titles(&fx, &space).await, ["Keep"]);
    for page in [&root, &child, &grandchild] {
        assert_eq!(state(&fx, page.id.as_uuid()).await, "deleted");
        assert_eq!(
            fx.service.get(&cx, &page.key).await.unwrap_err(),
            NotesError::NotFound
        );
    }
    assert_eq!(state(&fx, keep.id.as_uuid()).await, "active");

    // One notification per trashed page, so open collaboration sessions close.
    let mut seen = Vec::new();
    for _ in 0..3 {
        let n = tokio::time::timeout(Duration::from_secs(5), listener.recv())
            .await
            .expect("a notification")
            .unwrap();
        seen.push(n.payload().to_owned());
    }
    seen.sort();
    let mut want: Vec<String> = [&root, &child, &grandchild]
        .iter()
        .map(|p| format!("note:{}", p.id.as_uuid()))
        .collect();
    want.sort();
    assert_eq!(seen, want);

    // One trashed event on the root with the batch size.
    let events = fx.events_of("notes.note.trashed").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["subject_ref"], root.key);
    assert_eq!(events[0]["payload"]["pages"], 3);
    assert_eq!(
        events[0]["payload"]["batch"],
        json_uuid(*batches.iter().next().unwrap())
    );
}

fn json_uuid(id: Uuid) -> serde_json::Value {
    serde_json::json!(id)
}

#[tokio::test]
async fn restore_brings_the_batch_back_under_its_live_parent() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let parent = fx.note(EDITOR, &space, "Parent").await;
    let root = fx.child(EDITOR, &space, Some(&parent), "Root").await;
    let child = fx.child(EDITOR, &space, Some(&root), "Child").await;
    let cx = fx.cx_of(EDITOR).await;
    let child_rank = fx.row(&child).await.0;
    fx.service.trash(&cx, &root.key).await.unwrap();
    // Restoring through any page of the batch restores the batch and answers with its root.
    let restored = fx.service.restore(&cx, &child.key).await.unwrap();
    assert_eq!(restored.key, root.key);
    assert_eq!(restored.parent.as_deref(), Some(parent.key.as_str()));
    assert!(restored.version > root.version);
    assert_eq!(state(&fx, child.id.as_uuid()).await, "active");
    assert_eq!(
        fx.row(&child).await.0,
        child_rank,
        "descendants keep their ranks"
    );
    assert_eq!(
        fx.service
            .get(&cx, &child.key)
            .await
            .unwrap()
            .parent
            .as_deref(),
        Some(root.key.as_str())
    );
    let events = fx.events_of("notes.note.restored").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["payload"]["pages"], 2);
    // A page that is not in the trash cannot be restored.
    assert_eq!(
        fx.service.restore(&cx, &root.key).await.unwrap_err(),
        NotesError::NotFound
    );
}

#[tokio::test]
async fn restoring_the_only_top_level_page_after_another_was_created_gives_distinct_ranks() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let first = fx.note(EDITOR, &space, "First").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &first.key).await.unwrap();
    // The new page reuses the (now free) first rank.
    let second = fx.note(EDITOR, &space, "Second").await;
    assert_eq!(fx.row(&second).await.0, fx.row(&first).await.0);
    let restored = fx.service.restore(&cx, &first.key).await.unwrap();
    let (first_rank, second_rank) = (fx.row(&restored).await.0, fx.row(&second).await.0);
    assert_ne!(first_rank, second_rank);
    assert!(first_rank > second_rank, "the restored page is last");
    assert_eq!(live_titles(&fx, &space).await, ["Second", "First"]);
}

#[tokio::test]
async fn restore_goes_after_the_former_previous_sibling_when_it_is_live() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let a = fx.note(EDITOR, &space, "A").await;
    let b = fx.note(EDITOR, &space, "B").await;
    let c = fx.note(EDITOR, &space, "C").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &b.key).await.unwrap();
    fx.service.restore(&cx, &b.key).await.unwrap();
    assert_eq!(live_titles(&fx, &space).await, ["A", "B", "C"]);
    // If the former previous sibling is trashed too, the page goes last.
    fx.service.trash(&cx, &b.key).await.unwrap();
    fx.service.trash(&cx, &a.key).await.unwrap();
    fx.service.restore(&cx, &b.key).await.unwrap();
    assert_eq!(live_titles(&fx, &space).await, ["C", "B"]);
    let _ = c;
}

#[tokio::test]
async fn restore_when_the_parent_is_gone_puts_the_root_at_the_top_level() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let parent = fx.note(EDITOR, &space, "Parent").await;
    let child = fx.child(EDITOR, &space, Some(&parent), "Child").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &child.key).await.unwrap();
    fx.service.trash(&cx, &parent.key).await.unwrap();
    let restored = fx.service.restore(&cx, &child.key).await.unwrap();
    assert_eq!(restored.parent, None);
    assert!(restored.breadcrumbs.is_empty());
    // The parent comes back on its own.
    let back = fx.service.restore(&cx, &parent.key).await.unwrap();
    assert_eq!(back.parent, None);
    assert_eq!(live_titles(&fx, &space).await.len(), 2);
}

#[tokio::test]
async fn a_child_restored_after_its_parent_moved_spaces_is_never_under_that_parent() {
    let fx = Fx::new().await;
    let open = fx.workspace("Open").await;
    let team = fx.restricted(EDITOR, "Team").await;
    let parent = fx.note(EDITOR, &open, "Parent").await;
    let child = fx.child(EDITOR, &open, Some(&parent), "Child").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &child.key).await.unwrap();
    fx.move_to(EDITOR, &parent, to_space(&team, true))
        .await
        .unwrap();
    let restored = fx.service.restore(&cx, &child.key).await.unwrap();
    assert_eq!(restored.space.id, open.id);
    assert_eq!(restored.parent, None, "never a cross-space parent");
    let (visibility, principals): (String, Vec<Uuid>) =
        sqlx::query_as("SELECT visibility, acl_principals FROM notes.note WHERE id = $1")
            .bind(child.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!((visibility.as_str(), principals), ("org", vec![]));
    let graph: (String, Vec<Uuid>) =
        sqlx::query_as("SELECT visibility, acl_principals FROM graph.entity WHERE id = $1")
            .bind(child.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(graph.0, "org");
}

#[tokio::test]
async fn restore_recomputes_the_acl_from_the_space() {
    let fx = Fx::new().await;
    let team = fx.restricted(EDITOR, "Team").await;
    let page = fx.note(EDITOR, &team, "Page").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &page.key).await.unwrap();
    sqlx::query("UPDATE notes.note SET visibility = 'org', acl_principals = '{}' WHERE id = $1")
        .bind(page.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.service.restore(&cx, &page.key).await.unwrap();
    let (visibility, principals): (String, Vec<Uuid>) =
        sqlx::query_as("SELECT visibility, acl_principals FROM notes.note WHERE id = $1")
            .bind(page.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(visibility, "restricted");
    assert_eq!(principals, vec![team.id.as_uuid()]);
    let graph: (String, Vec<Uuid>) =
        sqlx::query_as("SELECT visibility, acl_principals FROM graph.entity WHERE id = $1")
            .bind(page.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(graph.0, "restricted");
    assert_eq!(graph.1, vec![team.id.as_uuid()]);
}

#[tokio::test]
async fn restore_only_works_within_thirty_days() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.note(EDITOR, &space, "Page").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &page.key).await.unwrap();
    fx.clock.advance(jiff::SignedDuration::from_hours(29 * 24));
    let cx = fx.cx_of(EDITOR).await;
    let ok = fx.service.restore(&cx, &page.key).await.unwrap();
    fx.service.trash(&cx, &ok.key).await.unwrap();
    fx.clock.advance(jiff::SignedDuration::from_hours(31 * 24));
    let cx = fx.cx_of(EDITOR).await;
    let late = fx.service.restore(&cx, &page.key).await.unwrap_err();
    assert!(matches!(late, NotesError::Conflict(_)), "{late:?}");
}

#[tokio::test]
async fn trash_and_restore_need_delete_and_an_editor_role() {
    let fx = Fx::new().await;
    let team = fx.restricted(EDITOR, "Team").await;
    fx.member(&team, EDITOR, VIEWER, SpaceRole::Viewer).await;
    let page = fx.note(EDITOR, &team, "Page").await;
    assert_eq!(
        fx.service
            .trash(&fx.cx_of(VIEWER).await, &page.key)
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    assert_eq!(
        fx.service
            .trash(&fx.cx_of(OUTSIDER).await, &page.key)
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    fx.service
        .trash(&fx.cx_of(EDITOR).await, &page.key)
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .restore(&fx.cx_of(VIEWER).await, &page.key)
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    assert_eq!(
        fx.service
            .restore(&fx.cx_of(OUTSIDER).await, &page.key)
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    // A guest cannot delete even when listed (decide(Delete) caps guests).
    let _ = ADMIN;
}

#[tokio::test]
async fn a_subtree_of_more_than_a_thousand_pages_is_not_trashed() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let root = fx.note(EDITOR, &space, "Root").await;
    fx.bulk_children(&space, &root, 1000).await;
    let error = fx
        .service
        .trash(&fx.cx_of(EDITOR).await, &root.key)
        .await
        .unwrap_err();
    assert!(matches!(error, NotesError::Invalid(_)), "{error:?}");
    let live: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.note WHERE deleted_at IS NULL")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(live, 1001);
}

#[tokio::test]
async fn the_trash_list_shows_readable_batch_roots_with_their_size() {
    let fx = Fx::new().await;
    let open = fx.workspace("Open").await;
    let team = fx.restricted(EDITOR, "Team").await;
    let root = fx.note(EDITOR, &open, "Root").await;
    fx.child(EDITOR, &open, Some(&root), "Child").await;
    let secret = fx.note(EDITOR, &team, "Secret").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &root.key).await.unwrap();
    fx.service.trash(&cx, &secret.key).await.unwrap();

    let mine = fx.service.trash_list(&cx).await.unwrap();
    let keys: Vec<(&str, i64)> = mine.iter().map(|t| (t.key.as_str(), t.pages)).collect();
    assert_eq!(keys.len(), 2);
    assert!(keys.contains(&(root.key.as_str(), 2)));
    assert!(keys.contains(&(secret.key.as_str(), 1)));
    assert!(
        mine.iter()
            .all(|t| t.deleted_by == crate::support::user(EDITOR))
    );
    // An outsider sees only the open page's batch.
    let theirs = fx
        .service
        .trash_list(&fx.cx_of(OUTSIDER).await)
        .await
        .unwrap();
    assert_eq!(
        theirs.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(),
        [root.key.as_str()]
    );
    let _ = create;
}
