//! Subscription bookkeeping is replay safe and uses current recipient permissions.
use crate::support::{Fx, create, member, user};
use wrapt_core::Ctx;
use wrapt_events::{EventFilter, Events};
use wrapt_graph::events::USER_MENTIONED;
use wrapt_tasks_api::{SetVisibility, TaskVisibility};

async fn fixture() -> (Fx, Events) {
    let fx = Fx::new().await;
    let late = wrapt_tasks::LateTasks::new();
    let spec = wrapt_tasks::subscriptions_consumer(late.clone());
    assert_eq!(spec.name, "tasks.subscriptions");
    assert!(
        matches!(spec.filter, EventFilter::Types(ref kinds) if kinds == &["comments.comment.created",USER_MENTIONED])
    );
    let events = Events::builder()
        .module(wrapt_graph::events::module_events())
        .module(wrapt_tasks::module_events())
        .module(wrapt_events::ModuleEvents {
            schema: wrapt_db::Schema::new("shell"),
            module: "comments",
            emitter: wrapt_events::Emitter::Module,
            events: vec![
                wrapt_events::EventSpec::new("comments.comment.created")
                    .version::<wrapt_shell_api::events::CommentEventV1>(1),
            ],
            describer: None,
        })
        .consumer(spec)
        .build()
        .unwrap();
    late.set(fx.deps.clone());
    (fx, events)
}
async fn subscribed(fx: &Fx) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT user_id::text,reason FROM tasks.subscription WHERE user_id=$1 ORDER BY task_id",
    )
    .bind(user(2).as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}
#[tokio::test]
async fn mention_subscription_replay_is_idempotent_even_after_manual_unsubscribe() {
    let (fx, events) = fixture().await;
    let cx = fx.cx(member(1));
    let task = fx
        .service
        .create(&cx, create("Fictional mention"))
        .await
        .unwrap();
    let mut tx = fx.tx().await;
    fx.graph
        .sync_user_mentions(&mut tx, task.id.as_uuid(), "description", &[user(2)])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    wrapt_testkit::events::drain(&events, fx.test.db())
        .await
        .unwrap();
    assert_eq!(
        subscribed(&fx).await,
        [(user(2).to_string(), "mentioned".into())]
    );
    fx.service
        .unsubscribe(&fx.cx(member(2)), &task.key)
        .await
        .unwrap();
    wrapt_testkit::events::replay(&events, fx.test.db(), "tasks.subscriptions")
        .await
        .unwrap();
    assert!(subscribed(&fx).await.is_empty());
    let processed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.processed_event WHERE consumer='tasks.subscriptions'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(processed, 1);
}
#[tokio::test]
async fn a_mentioned_user_who_cannot_read_the_current_task_is_not_subscribed() {
    let (fx, events) = fixture().await;
    let cx = fx.cx(member(1));
    let task = fx
        .service
        .create(&cx, create("Fictional changed permissions"))
        .await
        .unwrap();
    let mut tx = fx.tx().await;
    fx.graph
        .sync_user_mentions(&mut tx, task.id.as_uuid(), "description", &[user(2)])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    fx.service
        .set_visibility(
            &cx,
            &task.key,
            SetVisibility {
                visibility: TaskVisibility::Restricted,
                principals: vec![user(1).as_uuid()],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    wrapt_testkit::events::drain(&events, fx.test.db())
        .await
        .unwrap();
    assert!(subscribed(&fx).await.is_empty());
    // Delivery used the user's current identity, never the consumer's system principal.
    let sys = Ctx::system("tasks.tests", fx.clock.clone());
    assert!(fx.service.get(&sys, &task.key).await.is_ok());
}
