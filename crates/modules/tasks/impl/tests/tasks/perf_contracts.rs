//! PF-22 and PF-15: people are resolved in one batch outside the column lock, and the task
//! detail names attachment creators with one directory lookup.

use crate::support::{Fx, create, http::Api, member, user};
use wrapt_tasks_api::{MoveTask, NewRelation, RelationKind, TaskPatch, TaskStatus};
use wrapt_testkit::statements::{begin_count, capture};

fn attachment(owner: &str, n: u128, creator: u128) -> wrapt_files_api::FileMeta {
    use wrapt_files_api::{FileMeta, FileStatus, Purpose};
    FileMeta {
        id: uuid::Uuid::from_u128(n),
        owner_ref: owner.into(),
        purpose: Purpose::Attachment,
        filename: format!("guide-{n}.txt"),
        content_type: "text/plain".into(),
        size_bytes: 19,
        sha256: None,
        status: FileStatus::Ready,
        legal_hold: false,
        created_at: "2026-10-24T09:00:00Z".parse().unwrap(),
        created_by: user(creator).as_uuid(),
        agent_ref: None,
        content_url: format!("/api/v1/files/{}/content", uuid::Uuid::from_u128(n)),
    }
}

#[tokio::test]
async fn task_detail_costs_the_same_statements_for_one_and_five_attachment_creators() {
    let mut counts = Vec::new();
    for creators in [1_u128, 5] {
        let api = Api::new().await;
        api.create_ok("Fictional attachment owner").await;
        let files = (1..=creators.max(5))
            .map(|n| attachment("T-1", n, n.min(creators)))
            .collect();
        api.fx.files.set("T-1", files);
        let capture = capture();
        let response = api.get("tok-ann", "T-1").await;
        let statements = capture.finish();
        assert_eq!(response.status, 200, "{}", response.body);
        assert_eq!(response.body["attachments"].as_array().unwrap().len(), 5);
        counts.push((statements.len(), begin_count(&statements)));
    }
    assert_eq!(counts[0], counts[1], "{counts:?}");
}

/// The statements from the column lock to the last COMMIT of one operation, which is what other
/// writers of the column wait for.
fn lock_window(statements: &[String]) -> Vec<String> {
    let start = statements
        .iter()
        .position(|s| s.contains("pg_advisory_xact_lock"))
        .expect("the operation takes a column lock");
    let end = statements
        .iter()
        .rposition(|s| s.trim().eq_ignore_ascii_case("COMMIT"))
        .expect("the operation commits");
    statements[start..=end].to_vec()
}

fn identity_statements(window: &[String]) -> Vec<&String> {
    window.iter().filter(|s| s.contains("identity.")).collect()
}

#[tokio::test]
async fn create_move_and_update_hold_the_column_lock_without_identity_statements() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Assigned");
    input.assignee_id = Some(user(2));
    let capture = capture();
    let first = fx.service.create(&cx, input).await.unwrap();
    let created = capture.finish();
    let window = lock_window(&created);
    assert!(
        identity_statements(&window).is_empty(),
        "create: {window:#?}"
    );
    let second = fx.service.create(&cx, create("Second")).await.unwrap();
    let capture = self::capture();
    fx.service
        .move_task(
            &cx,
            &second.key,
            MoveTask {
                after: Some(first.key.clone()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let moved = capture.finish();
    let window = lock_window(&moved);
    assert!(identity_statements(&window).is_empty(), "move: {window:#?}");
    assert!(window.len() <= 40, "move: {window:#?}");
    let capture = self::capture();
    fx.service
        .update(
            &cx,
            &second.key,
            TaskPatch {
                status: Some(TaskStatus::Done),
                assignee_id: Some(Some(user(4))),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let updated = capture.finish();
    let window = lock_window(&updated);
    assert!(
        identity_statements(&window).is_empty(),
        "update: {window:#?}"
    );
}

#[tokio::test]
async fn merging_duplicates_holds_the_locks_for_the_same_statements_whatever_the_subscribers() {
    let mut counts = Vec::new();
    for subscribers in [1_u128, 4] {
        let fx = Fx::new().await;
        let cx = fx.cx(member(1));
        let from = fx.service.create(&cx, create("Source")).await.unwrap();
        let to = fx.service.create(&cx, create("Target")).await.unwrap();
        for n in 2..=subscribers {
            fx.service
                .subscribe(&fx.cx(member(n + 3)), &from.key)
                .await
                .unwrap();
        }
        let capture = capture();
        fx.service
            .add_relation(
                &cx,
                &from.key,
                NewRelation {
                    kind: RelationKind::DuplicateOf,
                    target: to.key.clone(),
                },
                None,
            )
            .await
            .unwrap();
        let window = lock_window(&capture.finish());
        assert!(
            identity_statements(&window).is_empty(),
            "{subscribers}: {window:#?}"
        );
        // Each copied subscription is one INSERT by design; everything else is constant.
        counts.push(
            window
                .iter()
                .filter(|s| !s.contains("INSERT INTO tasks.subscription"))
                .count(),
        );
    }
    assert_eq!(counts[0], counts[1], "{counts:?}");
}
