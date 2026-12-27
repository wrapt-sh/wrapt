//! Narrowing decisions after the files service has authorized the owner's graph ACL.
use crate::support::{Fx, create, member};
use wrapt_files_api::{AttachmentAction, Owner, PolicyDenial, Purpose, UploadFacts};
use wrapt_tasks::{LateAttachments, attachment_policy};
fn actions() -> Vec<AttachmentAction> {
    vec![
        AttachmentAction::Read,
        AttachmentAction::Upload(UploadFacts {
            purpose: Purpose::Attachment,
            size: 64,
            content_type: "image/png".into(),
            filename: "fictional.png".into(),
            verified: false,
        }),
        AttachmentAction::Delete,
    ]
}
async fn fixture() -> (Fx, Owner) {
    let fx = Fx::new().await;
    let task = fx
        .service
        .create(&fx.cx(member(1)), create("Owner"))
        .await
        .unwrap();
    let owner = Owner {
        id: task.id.as_uuid(),
        reference: task.key.parse().unwrap(),
        module: "tasks".into(),
        visibility: wrapt_authz::Visibility::Org,
        acl_principals: task.principals,
        data_class: None,
    };
    (fx, owner)
}

#[tokio::test]
async fn attachment_policy_allows_enabled_live_tasks_after_the_base_check() {
    let (fx, owner) = fixture().await;
    let late = LateAttachments::new();
    assert!(late.set(fx.deps.clone()));
    assert!(!late.set(fx.deps.clone()));
    let policy = attachment_policy(late);
    for action in actions() {
        assert_eq!(
            policy.authorize(&fx.cx(member(1)), &owner, action).await,
            Ok(())
        );
    }
}
#[tokio::test]
async fn attachment_policy_refuses_every_action_when_tasks_are_disabled() {
    let (fx, owner) = fixture().await;
    let late = LateAttachments::new();
    late.set(fx.deps.clone());
    let policy = attachment_policy(late);
    fx.gate(false).await;
    for action in actions() {
        assert_eq!(
            policy.authorize(&fx.cx(member(1)), &owner, action).await,
            Err(PolicyDenial::Forbidden)
        );
    }
}
#[tokio::test]
async fn attachment_policy_hides_deleted_or_missing_tasks_even_with_a_stale_graph_owner() {
    let (fx, mut owner) = fixture().await;
    let late = LateAttachments::new();
    late.set(fx.deps.clone());
    let policy = attachment_policy(late);
    fx.service
        .delete(&fx.cx(member(1)), &owner.reference.to_string(), None)
        .await
        .unwrap();
    for action in actions() {
        assert_eq!(
            policy.authorize(&fx.cx(member(1)), &owner, action).await,
            Err(PolicyDenial::NotFound)
        );
    }
    owner.id = uuid::Uuid::now_v7();
    assert_eq!(
        policy
            .authorize(&fx.cx(member(1)), &owner, AttachmentAction::Read)
            .await,
        Err(PolicyDenial::NotFound)
    );
}
#[tokio::test]
async fn attachment_policy_fails_closed_before_late_dependencies_are_filled() {
    let (fx, owner) = fixture().await;
    let policy = attachment_policy(LateAttachments::new());
    for action in actions() {
        assert_eq!(
            policy.authorize(&fx.cx(member(1)), &owner, action).await,
            Err(PolicyDenial::Forbidden)
        );
    }
}
