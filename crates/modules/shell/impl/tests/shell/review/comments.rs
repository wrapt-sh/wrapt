//! D14: proposal discussion belongs in the decision note, through both service and HTTP.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::json;
use support::review::*;
use wrapt_shell_api::{NewComment, Proposal, ShellError};

async fn setup() -> (ReviewFx, Proposal) {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let proposal = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&target), "comments", "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal;
    (fx, proposal)
}

#[tokio::test]
async fn create_service_refuses_a_resolved_review_subject() {
    let (fx, proposal) = setup().await;
    let result = fx
        .comments_svc()
        .create(
            &fx.ctx(1),
            NewComment {
                subject: proposal.reference,
                parent_id: None,
                body_md: "A decision belongs in its note".into(),
                anchor: None,
            },
        )
        .await;
    assert_eq!(
        result.unwrap_err(),
        ShellError::Invalid("discuss a proposal in its decision note".into())
    );
    assert_eq!(fx.comment_rows().await, 0);
}

#[tokio::test]
async fn list_service_refuses_a_resolved_review_subject() {
    let (fx, proposal) = setup().await;
    let result = fx
        .comments_svc()
        .list(&fx.ctx(1), &proposal.reference, None, 50)
        .await;
    assert_eq!(
        result.unwrap_err(),
        ShellError::Invalid("discuss a proposal in its decision note".into())
    );
}

#[tokio::test]
async fn create_http_on_pc_returns_422_and_decision_note_guidance() {
    let (fx, proposal) = setup().await;
    let reply = fx
        .api()
        .call(
            "u1",
            "POST",
            "/api/v1/comments",
            "/api/v1/comments",
            Some(json!({"subject":proposal.reference, "body_md":"Use the decision note"})),
        )
        .await;
    assert_eq!(
        (reply.status, reply.code()),
        (422, "validation_failed"),
        "{:?}",
        reply.body
    );
    assert_eq!(
        reply.body["detail"],
        "invalid: discuss a proposal in its decision note"
    );
    assert_eq!(fx.comment_rows().await, 0);
}

#[tokio::test]
async fn list_http_on_pc_returns_422_and_decision_note_guidance() {
    let (fx, proposal) = setup().await;
    let reply = fx
        .api()
        .call(
            "u1",
            "GET",
            "/api/v1/comments",
            &format!("/api/v1/comments?subject={}", proposal.key),
            None,
        )
        .await;
    assert_eq!(
        (reply.status, reply.code()),
        (422, "validation_failed"),
        "{:?}",
        reply.body
    );
    assert_eq!(
        reply.body["detail"],
        "invalid: discuss a proposal in its decision note"
    );
}
