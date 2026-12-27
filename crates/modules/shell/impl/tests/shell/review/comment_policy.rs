//! WK2a H1: a registered `CommentPolicy` refuses comment creation and editing on its prefix
//! (other prefixes are covered end to end in the app's Notes
//! comment test).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use crate::support::review::*;
use serde_json::json;
use std::sync::atomic::Ordering;
use wrapt_shell_api::{NewComment, ShellError};

fn new(subject: &crate::support::Entity, body: &str) -> NewComment {
    NewComment {
        subject: subject.reference.clone(),
        parent_id: None,
        body_md: body.to_owned(),
        anchor: None,
    }
}

#[tokio::test]
async fn a_refusing_policy_makes_create_and_edit_forbidden() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let svc = fx.comments_svc();

    let kept = svc.create(&fx.ctx(1), new(&target, "fine")).await.unwrap();
    fx.handler
        .controls
        .comment_refused
        .store(true, Ordering::SeqCst);

    assert_eq!(
        svc.create(&fx.ctx(1), new(&target, "refused"))
            .await
            .unwrap_err(),
        ShellError::Forbidden
    );
    assert_eq!(
        svc.edit(&fx.ctx(1), kept.id, "edited".into(), None)
            .await
            .unwrap_err(),
        ShellError::Forbidden
    );
    fx.handler
        .controls
        .comment_refused
        .store(false, Ordering::SeqCst);
    svc.edit(&fx.ctx(1), kept.id, "edited".into(), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_refusing_policy_makes_close_and_reopen_forbidden() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let svc = fx.comments_svc();
    let root = svc.create(&fx.ctx(1), new(&target, "fine")).await.unwrap();
    fx.handler
        .controls
        .comment_refused
        .store(true, Ordering::SeqCst);
    assert_eq!(
        svc.resolve(&fx.ctx(1), root.id, true).await.unwrap_err(),
        ShellError::Forbidden
    );
    fx.handler
        .controls
        .comment_refused
        .store(false, Ordering::SeqCst);
    let closed = svc.resolve(&fx.ctx(1), root.id, true).await.unwrap();
    assert!(closed.resolved_at.is_some());
    fx.handler
        .controls
        .comment_refused
        .store(true, Ordering::SeqCst);
    assert_eq!(
        svc.resolve(&fx.ctx(1), root.id, false).await.unwrap_err(),
        ShellError::Forbidden
    );
}

#[tokio::test]
async fn a_new_root_comment_names_the_policys_recipients_minus_the_author_and_the_mentioned() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let svc = fx.comments_svc();
    // user 1 writes; the policy names users 1 (the author), 2 (mentioned) and 3 (neither)
    *fx.handler.controls.comment_recipients.lock().unwrap() =
        vec![support::user(1), support::user(2), support::user(3)];
    let root = svc
        .create(&fx.ctx(1), new(&target, "hello @user2"))
        .await
        .unwrap();
    let reply = svc
        .create(
            &fx.ctx(1),
            NewComment {
                parent_id: Some(root.id),
                ..new(&target, "a reply")
            },
        )
        .await
        .unwrap();
    let payloads: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT payload->>'id', payload FROM events.outbox WHERE type = 'comments.comment.created' ORDER BY id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let of = |id: &str| payloads.iter().find(|p| p.0 == id).unwrap().1.clone();
    assert_eq!(
        of(&root.id.to_string())["subject_recipient_ids"],
        json!([support::user(3).to_string()])
    );
    assert_eq!(
        of(&reply.id.to_string())["subject_recipient_ids"],
        json!([])
    );
}
