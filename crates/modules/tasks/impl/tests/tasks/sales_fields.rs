//! The `sales` type's CRM link fields (CC4 D21).

use crate::support::{Fx, create, member};
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_tasks_api::{TaskPatch, TasksError};

fn sales(custom: Value) -> wrapt_tasks_api::CreateTask {
    let mut input = create("Follow-up: Kestrel Robotics");
    input.type_key = "sales".into();
    input.custom = serde_json::from_value(custom).unwrap();
    input
}
fn pointer(e: TasksError, expected: &str) {
    let TasksError::Invalid(errors) = e else {
        panic!("expected field error, got {e:?}")
    };
    assert!(errors.iter().any(|e| e.pointer == expected), "{errors:?}");
}

#[tokio::test]
async fn sales_task_accepts_the_crm_fields_and_the_event_snapshot_carries_them() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx
        .service
        .create(
            &cx,
            sales(json!({"company":"C-1","contact":"P-2","next_action_kind":"meeting"})),
        )
        .await
        .unwrap();
    assert_eq!(task.custom["company"], "C-1");
    assert_eq!(task.custom["contact"], "P-2");
    assert_eq!(task.custom["next_action_kind"], "meeting");
    let created = fx.events("tasks.task.created").await;
    let payload: Value = created[0].get("payload");
    assert_eq!(payload["custom"]["company"], "C-1");
    assert_eq!(payload["custom"]["contact"], "P-2");
    assert_eq!(payload["custom"]["next_action_kind"], "meeting");
}

#[tokio::test]
async fn sales_fields_are_validated() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for (custom, ptr) in [
        (json!({"company":"T-1"}), "/custom/company"),
        (json!({"contact":"C-1"}), "/custom/contact"),
        (
            json!({"next_action_kind":"call"}),
            "/custom/next_action_kind",
        ),
    ] {
        pointer(
            fx.service.create(&cx, sales(custom)).await.unwrap_err(),
            ptr,
        );
    }
    let mut dev = create("A dev task");
    dev.custom = serde_json::from_value(json!({"company":"C-1"})).unwrap();
    pointer(
        fx.service.create(&cx, dev).await.unwrap_err(),
        "/custom/company",
    );
    assert_eq!(fx.count().await, 0);
}

#[tokio::test]
async fn sales_company_is_optional_and_can_be_set_later() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, sales(json!({}))).await.unwrap();
    assert!(task.custom.is_empty());
    let patch: TaskPatch = serde_json::from_value(json!({"custom":{"company":"C-3"}})).unwrap();
    let updated = fx
        .service
        .update(&cx, &task.key, patch, Some(task.version))
        .await
        .unwrap();
    assert_eq!(updated.custom["company"], "C-3");
}
