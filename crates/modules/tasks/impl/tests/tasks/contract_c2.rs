//! C2's accepted-origin contract through the public TasksService only.
use crate::support::{Fx, create, member};
use wrapt_core::{Actor, Ctx};
use wrapt_tasks_api::*;

#[tokio::test]
async fn validate_origin_accepts_workflow_work_and_refuses_suggested_canceled_deleted_and_unreadable()
 {
    let fx = Fx::new().await;
    let tasks = wrapt_tasks::service(fx.deps.clone());
    let cx = fx.cx(member(1));
    let integration = Ctx::builder(
        Actor::Integration {
            user_id: crate::support::user(2),
            integration: "fictional-analytics".into(),
        },
        member(2),
        fx.clock.clone(),
    )
    .build()
    .unwrap();
    let readers = [
        cx.clone(),
        Ctx::system("ab", fx.clock.clone()),
        integration,
        fx.agent_cx(true),
    ];
    for status in [
        TaskStatus::Todo,
        TaskStatus::Backlog,
        TaskStatus::InProgress,
        TaskStatus::InReview,
        TaskStatus::Done,
    ] {
        let mut input = create("Fictional experiment origin");
        input.status = Some(status);
        let task = tasks.create(&cx, input).await.unwrap();
        for reader in &readers {
            let origin = tasks.validate_origin(reader, &task.key).await.unwrap();
            assert_eq!(origin.id, task.id);
            assert_eq!(origin.key, task.key);
            assert_eq!(origin.title, task.title);
            assert_eq!(origin.type_key, task.type_key);
            assert_eq!(origin.version, task.version);
        }
    }
    for status in [TaskStatus::Suggested, TaskStatus::Canceled] {
        let mut input = create("Invalid origin");
        input.status = Some(status);
        input.mode = (status == TaskStatus::Suggested).then_some(Mode::Suggest);
        input.cancel_reason = (status == TaskStatus::Canceled).then_some(CancelReason::WontDo);
        let task = tasks.create(&cx, input).await.unwrap();
        assert!(matches!(
            tasks.validate_origin(&cx, &task.key).await,
            Err(TasksError::Invalid(_))
        ));
    }
    let deleted = tasks.create(&cx, create("Deleted origin")).await.unwrap();
    tasks.delete(&cx, &deleted.key, None).await.unwrap();
    assert!(matches!(
        tasks.validate_origin(&cx, &deleted.key).await,
        Err(TasksError::Invalid(_))
    ));
    let mut input = create("Private origin");
    input.visibility = Some(TaskVisibility::Restricted);
    let private = tasks.create(&cx, input).await.unwrap();
    for key in [&private.key, "T-999", "invalid"] {
        assert_eq!(
            tasks
                .validate_origin(&fx.cx(member(2)), key)
                .await
                .unwrap_err(),
            TasksError::NotFound
        );
    }
    fx.gate(false).await;
    assert_eq!(
        tasks.validate_origin(&cx, "invalid").await.unwrap_err(),
        TasksError::Disabled
    );
}
